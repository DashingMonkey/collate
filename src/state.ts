import { create } from 'zustand';
import {
  formatAppError,
  formatDiscoveryLimitation,
  parseAiLanguagePreference,
  resolveLocalePreference,
  type AiLanguagePreference,
  type LocalePreference,
  type ResolvedLocale,
} from '../shared/i18n';
import { DEFAULT_EXCLUSIONS, profileModels } from '../shared/models';
import {
  type Capabilities,
  type GitOperation,
  type MarketplaceCatalogResponse,
  type MessageDraft,
  type MessageStreamEvent,
  type ModelSelection,
  type Phase,
  type Profile,
  type Report,
  type Repository,
  type RepositoryStatus,
  type Result,
  type Skill,
  type Task,
  type Workspace,
} from '../shared/types';
import { i18n, setRendererLocale } from './i18n';
import { createToast, dropToast, pushToast, type Toast, type ToastKind, type ToastOptions } from './toast';
import {
  COMPOSER_DEFAULT_HEIGHT,
  COMPOSER_MIN_HEIGHT,
  resolveAccent,
  resolveTheme,
  sanitizeSelectedModels,
  syncDocumentAppearance,
  toggleSelectedModel,
  type AccentTheme,
  type ColorTheme,
  type ToggleModelSelectionStatus,
} from './workbench';

export type { Toast, ToastKind, ToastOptions } from './toast';

export function unwrap<T>(result: Result<T>): T {
  if (!result.ok) throw Object.assign(new Error(result.error.message), result.error);
  return result.result;
}
export async function call<T>(request: Promise<Result<T>>) {
  return unwrap(await request);
}

export interface WorkspaceUI {
  phase: Phase;
  sidebar: 'files' | 'commit' | 'history' | 'reports';
  collapsed: boolean;
  leftWidth: number;
  rightWidth: number;
  composerHeight: number;
  showIgnored: boolean;
  skillId: string;
}
export type PersistedWorkspaceUI = Partial<WorkspaceUI>;
export interface EditorDraft {
  text: string;
  version: number;
  edit: number;
  candidate?: string;
  generating?: boolean;
  cancelling?: boolean;
  genRequestId?: string;
  genPhase?: 'preparing' | 'streaming';
  genStartedAt?: number;
  /** 生成覆盖前保留的原草稿：用于失败回滚及完成后一键恢复手动输入。 */
  previousText?: string;
  saving?: boolean;
}
export const defaultWorkspaceUi: WorkspaceUI = {
  phase: 'staging',
  sidebar: 'commit',
  collapsed: false,
  leftWidth: 332,
  rightWidth: 340,
  composerHeight: COMPOSER_DEFAULT_HEIGHT,
  showIgnored: false,
  skillId: '',
};
export function resolveWorkspaceUi(
  saved?: (Partial<WorkspaceUI> & { width?: number }) | undefined,
  fallbackSidebar: WorkspaceUI['sidebar'] = defaultWorkspaceUi.sidebar,
): WorkspaceUI {
  // 旧版本只有一个共用宽度，读取时迁移到左栏，避免升级后回到默认值。
  const legacy = saved && typeof saved.width === 'number' ? saved.width : undefined;
  // 旧版左栏叫 explorer（更改），v3 起合并为 commit（提交）。
  const rawSidebar = (saved as { sidebar?: string } | undefined)?.sidebar;
  // 清理旧版持久化残留的内置多代理 Skill ID。
  const legacyBuiltinMulti = saved?.skillId === 'builtin:multi-agent';
  return {
    phase: saved?.phase ?? defaultWorkspaceUi.phase,
    sidebar:
      rawSidebar === 'files' ||
      rawSidebar === 'explorer' ||
      rawSidebar === 'commit' ||
      rawSidebar === 'history' ||
      rawSidebar === 'reports'
        ? rawSidebar === 'explorer'
          ? 'commit'
          : rawSidebar
        : fallbackSidebar,
    collapsed: saved?.collapsed ?? defaultWorkspaceUi.collapsed,
    leftWidth: saved?.leftWidth ?? legacy ?? defaultWorkspaceUi.leftWidth,
    rightWidth: saved?.rightWidth ?? defaultWorkspaceUi.rightWidth,
    composerHeight:
      typeof saved?.composerHeight === 'number' && Number.isFinite(saved.composerHeight)
        ? Math.max(COMPOSER_MIN_HEIGHT, Math.round(saved.composerHeight))
        : defaultWorkspaceUi.composerHeight,
    showIgnored: saved?.showIgnored ?? defaultWorkspaceUi.showIgnored,
    skillId: legacyBuiltinMulti ? '' : (saved?.skillId ?? defaultWorkspaceUi.skillId),
  };
}
interface State {
  ready: boolean;
  windowLabel: string;
  openedWorkspaces: Record<string, string>;
  toasts: Toast[];
  statusErrors: Record<string, string>;
  capabilities: Capabilities | null;
  workspaces: Workspace[];
  activeId: string;
  repositories: Repository[];
  repoLists: Record<string, Repository[]>;
  reposLoading: boolean;
  statuses: Record<string, RepositoryStatus>;
  profiles: Profile[];
  profileId: string;
  selectedModel: string;
  multiModelEnabled: boolean;
  selectedModels: ModelSelection[];
  exclusions: string[];
  theme: ColorTheme;
  accent: AccentTheme;
  locale: LocalePreference;
  systemLocale: ResolvedLocale;
  resolvedLocale: ResolvedLocale;
  aiLanguage: AiLanguagePreference;
  soundEnabled: boolean;
  workspaceUi: Record<string, PersistedWorkspaceUI>;
  drafts: Record<string, EditorDraft>;
  tasks: Record<string, Task[]>;
  sessionFailures: Record<string, Task>;
  reports: Record<string, Report>;
  operations: Record<string, GitOperation>;
  skills: Skill[];
  marketplaceCatalog: MarketplaceCatalogResponse | null;
  marketplaceLoading: boolean;
  marketplaceRefreshing: boolean;
  installingCatalogIds: Record<string, boolean>;
  trustedRepoIds: string[];
  closing: boolean;
  busy: Record<string, boolean>;
  init: () => Promise<void>;
  refresh: (repoId?: string, options?: { skipRepoDetails?: boolean }) => Promise<void>;
  open: () => Promise<void>;
  activate: (id: string) => Promise<void>;
  forgetWorkspace: (id: string) => Promise<void>;
  pinWorkspace: (id: string) => Promise<void>;
  setWorkspaceTrust: (workspaceId: string, trusted: boolean) => Promise<void>;
  syncTrustedRepos: () => Promise<void>;
  revealWorkspace: (id: string) => Promise<void>;
  applySettingsChanged: (
    key: 'shell' | 'exclusions' | 'consistencyMode' | 'capabilities',
    value: unknown,
  ) => void;
  syncProfiles: () => Promise<void>;
  syncSkills: () => Promise<void>;
  syncWorkspaces: () => Promise<void>;
  setOpenedWorkspaces: (opened: Record<string, string>) => void;
  ui: () => WorkspaceUI;
  setUi: (patch: Partial<WorkspaceUI>) => void;
  edit: (repo: string, text: string) => void;
  applyMessageStream: (event: MessageStreamEvent) => void;
  restorePreviousDraft: (repo: string) => void;
  saveDraft: (repo: string) => Promise<MessageDraft>;
  setError: (e: unknown) => void;
  notify: (kind: ToastKind, message: string, options?: ToastOptions) => void;
  dismissToast: (id: string) => void;
  clearSessionFailure: (workspaceId: string) => void;
  persist: () => Promise<void>;
  persistShell: (
    patch: Partial<
      Pick<
        State,
        | 'theme'
        | 'accent'
        | 'locale'
        | 'aiLanguage'
        | 'soundEnabled'
        | 'profileId'
        | 'selectedModel'
        | 'multiModelEnabled'
        | 'selectedModels'
      >
    >,
  ) => Promise<void>;
  setBusy: (key: string, value: boolean) => void;
  setTheme: (next?: ColorTheme) => void;
  setAccent: (accent: AccentTheme) => void;
  setLocale: (locale: LocalePreference) => void;
  setAiLanguage: (aiLanguage: AiLanguagePreference) => void;
  setSoundEnabled: (enabled: boolean) => void;
  selectProfile: (id: string, model?: string) => void;
  setMultiModelEnabled: (enabled: boolean) => void;
  toggleModelSelection: (profileId: string, model: string) => ToggleModelSelectionStatus;
  removeModelSelection: (profileId: string, model: string) => ToggleModelSelectionStatus;
  saveExclusions: (patterns: string[]) => Promise<void>;
  loadSkills: () => Promise<void>;
  loadMarketplace: (options?: { forceRefresh?: boolean }) => Promise<void>;
  installMarketplaceSkill: (itemId: string, options?: { silent?: boolean }) => Promise<Skill>;
  importSkill: (params: {
    source: 'folder' | 'zip' | 'git';
    url?: string;
    subpath?: string;
  }) => Promise<Skill>;
  createSkill: (params: { name: string; description: string; content: string }) => Promise<Skill>;
  updateSkill: (params: {
    skillId: string;
    name?: string;
    description?: string;
    content?: string;
    resetMeta?: boolean;
  }) => Promise<Skill>;
  pullSkill: (id: string) => Promise<Skill>;
  removeSkill: (id: string) => Promise<void>;
  toggleSkill: (id: string, enabled: boolean) => Promise<void>;
}
let persistTimer: ReturnType<typeof setTimeout> | undefined;
let persistence = Promise.resolve();
const draftSaveQueues = new Map<string, Promise<void>>();
const REFRESH_REPO_CONCURRENCY = 4;

async function mapWithConcurrency<T, R>(
  items: T[],
  concurrency: number,
  worker: (item: T, index: number) => Promise<R>,
): Promise<R[]> {
  if (items.length === 0) return [];
  const results = new Array<R>(items.length);
  let cursor = 0;
  const count = Math.min(Math.max(1, concurrency), items.length);
  await Promise.all(
    Array.from({ length: count }, async () => {
      while (cursor < items.length) {
        const index = cursor++;
        results[index] = await worker(items[index], index);
      }
    }),
  );
  return results;
}

/** Git 整体不可用（未安装/版本过低）时不按仓库逐条报错，只在状态栏提示。 */
const GIT_UNAVAILABLE_CODES = new Set(['GIT_NOT_FOUND', 'GIT_VERSION_TOO_OLD']);
const isGitUnavailable = (code: string) => GIT_UNAVAILABLE_CODES.has(code);
let refreshSeq = 0;
const latestTaskRefreshSeq = new Map<string, number>();
const latestRepoRefreshSeq = new Map<string, number>();
let marketplaceSeq = 0;
let marketplaceRefreshInFlight = 0;
const inFlightMarketplaceInstalls = new Map<string, Promise<Skill>>();
const MARKETPLACE_CLIENT_TTL_MS = 6 * 60 * 60 * 1000;

function isMarketplaceCatalogStale(catalog: MarketplaceCatalogResponse): boolean {
  if (catalog.stale || catalog.source === 'snapshot' || !catalog.fetchedAt) return true;
  const fetchedMs = Date.parse(catalog.fetchedAt);
  if (!Number.isFinite(fetchedMs)) return true;
  const now = Date.now();
  return fetchedMs > now || now - fetchedMs >= MARKETPLACE_CLIENT_TTL_MS;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

/** 清洗持久化草稿，防止损坏或手改的 workspaceUi 导致 draft.text.trim() 崩溃整页。 */
function sanitizePersistedDrafts(raw: unknown): Record<string, EditorDraft> {
  if (!isPlainRecord(raw)) return {};
  const cleaned: Record<string, EditorDraft> = {};
  for (const [repoId, item] of Object.entries(raw)) {
    if (!isPlainRecord(item)) continue;
    if (typeof item.text !== 'string') continue;
    const version =
      typeof item.version === 'number' && Number.isFinite(item.version) && item.version >= 0
        ? item.version
        : 0;
    const edit =
      typeof item.edit === 'number' && Number.isFinite(item.edit) && item.edit >= 0 ? item.edit : 0;
    cleaned[repoId] = { text: item.text, version, edit };
  }
  return cleaned;
}

function sanitizePersistedWorkspaceUiEntry(raw: Record<string, unknown>): PersistedWorkspaceUI {
  const cleaned: PersistedWorkspaceUI = {};
  if (raw.phase === 'staging' || raw.phase === 'review' || raw.phase === 'commit') {
    cleaned.phase = raw.phase;
  }
  const rawSidebar = raw.sidebar;
  if (
    rawSidebar === 'files' ||
    rawSidebar === 'explorer' ||
    rawSidebar === 'commit' ||
    rawSidebar === 'history' ||
    rawSidebar === 'reports'
  ) {
    cleaned.sidebar = rawSidebar === 'explorer' ? 'commit' : rawSidebar;
  }
  if (typeof raw.collapsed === 'boolean') {
    cleaned.collapsed = raw.collapsed;
  }
  const legacyWidth = typeof raw.width === 'number' && Number.isFinite(raw.width) ? raw.width : undefined;
  if (typeof raw.leftWidth === 'number' && Number.isFinite(raw.leftWidth)) {
    cleaned.leftWidth = raw.leftWidth;
  } else if (legacyWidth !== undefined) {
    cleaned.leftWidth = legacyWidth;
  }
  if (typeof raw.rightWidth === 'number' && Number.isFinite(raw.rightWidth)) {
    cleaned.rightWidth = raw.rightWidth;
  }
  if (typeof raw.composerHeight === 'number' && Number.isFinite(raw.composerHeight)) {
    cleaned.composerHeight = Math.max(COMPOSER_MIN_HEIGHT, Math.round(raw.composerHeight));
  }
  if (typeof raw.showIgnored === 'boolean') {
    cleaned.showIgnored = raw.showIgnored;
  }
  if (typeof raw.skillId === 'string') {
    cleaned.skillId = raw.skillId === 'builtin:multi-agent' ? '' : raw.skillId;
  }
  return cleaned;
}

export function sanitizePersistedWorkspaceUi(raw: unknown): Record<string, PersistedWorkspaceUI> {
  if (!isPlainRecord(raw)) return {};
  const cleaned: Record<string, PersistedWorkspaceUI> = {};
  for (const [workspaceId, item] of Object.entries(raw)) {
    if (!isPlainRecord(item)) continue;
    cleaned[workspaceId] = sanitizePersistedWorkspaceUiEntry(item);
  }
  return cleaned;
}

export function defaultSidebarForWorkspace(
  state: Pick<
    State,
    'capabilities' | 'workspaces' | 'activeId' | 'repositories' | 'repoLists' | 'reposLoading'
  >,
  workspaceId = state.activeId,
): WorkspaceUI['sidebar'] {
  if (!state.capabilities?.git) return 'files';
  if (workspaceId === state.activeId) {
    const activeWorkspace = state.workspaces.find((w) => w.id === workspaceId);
    const activeReposLoaded = Boolean(workspaceId && workspaceId in state.repoLists);
    const knownHasGitRepos =
      state.reposLoading || !activeReposLoaded
        ? (activeWorkspace?.repositoryIds.length ?? 0) > 0
        : state.repositories.length > 0;
    return knownHasGitRepos ? 'commit' : 'files';
  }
  const list = state.repoLists[workspaceId];
  if (list) return list.length > 0 ? 'commit' : 'files';
  const ws = state.workspaces.find((w) => w.id === workspaceId);
  return (ws?.repositoryIds.length ?? 0) > 0 ? 'commit' : 'files';
}
/** 同一提示 1.2s 内重复触发视为轮询抖动，不重排、不累加计数。 */
const TOAST_QUIET_MS = 1200;
/** 仓库不支持的 Git 特性每次启动只提醒一次，避免每 4 秒轮询都弹。 */
const announcedFeatures = new Set<string>();
const schedulePersist = () => {
  clearTimeout(persistTimer);
  persistTimer = setTimeout(() => {
    persistTimer = undefined;
    void useApp.getState().persist().catch(useApp.getState().setError);
  }, 350);
};
/** 切换或清空 activeId 之前立即刷盘待触发的防抖持久化，避免旧工作空间修改落丢。 */
const flushPendingPersist = () => {
  if (persistTimer !== undefined) {
    void useApp.getState().persist().catch(useApp.getState().setError);
  }
};
const persistShellPatch = (patch: Record<string, unknown>) => {
  const save = async () => {
    await call(
      window.collate.settings.set({
        key: 'shell',
        value: patch,
      }),
    );
  };
  persistence = persistence.catch(() => {}).then(save);
  return persistence;
};

const initialWindowLabel =
  typeof window !== 'undefined' &&
  typeof window.collate?.windowLabel === 'string' &&
  window.collate.windowLabel
    ? window.collate.windowLabel
    : 'main';
const initialSystemLocale: ResolvedLocale =
  typeof window !== 'undefined' && window.collate?.systemLocale === 'en' ? 'en' : 'zh-CN';
const initialResolvedLocale: ResolvedLocale =
  typeof window !== 'undefined' && window.collate?.initialLocale === 'en' ? 'en' : 'zh-CN';
const initialTheme: ColorTheme = resolveTheme(
  typeof window !== 'undefined' ? window.collate?.initialTheme : undefined,
);
const initialAccent: AccentTheme = resolveAccent(
  typeof window !== 'undefined' ? window.collate?.initialAccent : undefined,
);
syncDocumentAppearance(initialTheme, initialAccent);

export const useApp = create<State>((set, get) => ({
  ready: false,
  windowLabel: initialWindowLabel,
  openedWorkspaces: {},
  toasts: [],
  statusErrors: {},
  capabilities: null,
  workspaces: [],
  activeId: '',
  repositories: [],
  repoLists: {},
  reposLoading: false,
  statuses: {},
  profiles: [],
  profileId: '',
  selectedModel: '',
  multiModelEnabled: false,
  selectedModels: [],
  exclusions: [...DEFAULT_EXCLUSIONS],
  trustedRepoIds: [],
  theme: initialTheme,
  accent: initialAccent,
  locale: 'system',
  systemLocale: initialSystemLocale,
  resolvedLocale: initialResolvedLocale,
  aiLanguage: 'ui',
  soundEnabled: false,
  workspaceUi: {},
  drafts: {},
  tasks: {},
  sessionFailures: {},
  reports: {},
  operations: {},
  skills: [],
  marketplaceCatalog: null,
  marketplaceLoading: false,
  marketplaceRefreshing: false,
  installingCatalogIds: {},
  closing: false,
  busy: {},
  setError: (error) => {
    if (error === null) return;
    get().notify('error', formatAppError(error, i18n.t));
  },
  notify: (kind, message, options = {}) => {
    const now = Date.now();
    const next = createToast(kind, message, options, now);
    const existing = get().toasts.find((toast) => toast.id === next.id);
    // 同一条提示在静默窗口内重复触发（例如轮询、连点）时保持原样，不刷新计时。
    if (existing && now - existing.createdAt < TOAST_QUIET_MS) return;
    set((s) => ({ toasts: pushToast(s.toasts, next) }));
  },
  dismissToast: (id) => {
    const toasts = get().toasts;
    if (!toasts.some((toast) => toast.id === id)) return;
    set({ toasts: dropToast(toasts, id) });
  },
  clearSessionFailure: (workspaceId) => {
    if (!workspaceId || !(workspaceId in get().sessionFailures)) return;
    set((s) => {
      const next = { ...s.sessionFailures };
      delete next[workspaceId];
      return { sessionFailures: next };
    });
  },
  setBusy: (key, value) => set((s) => ({ busy: { ...s.busy, [key]: value } })),
  ui: () => {
    const s = get();
    return resolveWorkspaceUi(s.workspaceUi[s.activeId], defaultSidebarForWorkspace(s, s.activeId));
  },
  setUi: (patch) => {
    if (!get().activeId) return;
    // 仅合并显式修改的字段，避免把默认 sidebar='commit' 提前写入无 Git 工作空间的持久化状态。
    set((s) => ({
      workspaceUi: {
        ...s.workspaceUi,
        [s.activeId]: { ...s.workspaceUi[s.activeId], ...patch },
      },
    }));
    schedulePersist();
  },
  edit: (repo, text) => {
    set((s) => ({
      drafts: {
        ...s.drafts,
        [repo]: {
          ...s.drafts[repo],
          text,
          version: s.drafts[repo]?.version ?? 0,
          edit: (s.drafts[repo]?.edit ?? 0) + 1,
          previousText: undefined,
          candidate: undefined,
        },
      },
    }));
    schedulePersist();
  },
  applyMessageStream: (event) => {
    set((s) => {
      const current = s.drafts[event.repoId];
      if (!current?.generating || current.genRequestId !== event.requestId) return s;
      if (event.phase === 'preparing') {
        return {
          drafts: {
            ...s.drafts,
            [event.repoId]: { ...current, genPhase: 'preparing' },
          },
        };
      }
      if (event.phase === 'streaming') {
        if (!event.text) return s;
        return {
          drafts: {
            ...s.drafts,
            [event.repoId]: {
              ...current,
              genPhase: 'streaming',
              text: event.text,
              edit: current.edit + 1,
            },
          },
        };
      }
      if (event.phase === 'done') {
        const keepPrev =
          current.previousText !== undefined &&
          current.previousText.trim().length > 0 &&
          current.previousText !== event.text
            ? current.previousText
            : undefined;
        return {
          drafts: {
            ...s.drafts,
            [event.repoId]: {
              ...current,
              text: event.text,
              edit: current.edit + 1,
              generating: false,
              cancelling: false,
              genRequestId: undefined,
              genPhase: undefined,
              genStartedAt: undefined,
              previousText: keepPrev,
              candidate: undefined,
            },
          },
        };
      }
      if (event.phase === 'cancelled') {
        const hasPartial = Boolean(event.text);
        const nextText = hasPartial ? event.text : (current.previousText ?? current.text);
        const keepPrev =
          hasPartial &&
          current.previousText !== undefined &&
          current.previousText.trim().length > 0 &&
          current.previousText !== event.text
            ? current.previousText
            : undefined;
        return {
          drafts: {
            ...s.drafts,
            [event.repoId]: {
              ...current,
              text: nextText,
              edit: hasPartial ? current.edit + 1 : current.edit,
              generating: false,
              cancelling: false,
              genRequestId: undefined,
              genPhase: undefined,
              genStartedAt: undefined,
              previousText: keepPrev,
              candidate: undefined,
            },
          },
        };
      }
      return {
        drafts: {
          ...s.drafts,
          [event.repoId]: {
            ...current,
            text: current.previousText ?? current.text,
            generating: false,
            cancelling: false,
            genRequestId: undefined,
            genPhase: undefined,
            genStartedAt: undefined,
            previousText: undefined,
            candidate: undefined,
          },
        },
      };
    });
  },
  restorePreviousDraft: (repo) => {
    const current = get().drafts[repo];
    if (!current || current.previousText === undefined || current.generating) return;
    const restored = current.previousText;
    set((s) => ({
      drafts: {
        ...s.drafts,
        [repo]: {
          ...s.drafts[repo],
          text: restored,
          edit: (s.drafts[repo]?.edit ?? 0) + 1,
          previousText: undefined,
          candidate: undefined,
        },
      },
    }));
    schedulePersist();
  },
  setTheme: (next) => {
    const theme = resolveTheme(next ?? (get().theme === 'dark' ? 'light' : 'dark'));
    syncDocumentAppearance(theme, get().accent);
    set({ theme });
    void persistShellPatch({ theme }).catch(get().setError);
  },
  setAccent: (accent) => {
    const nextAccent = resolveAccent(accent);
    syncDocumentAppearance(get().theme, nextAccent);
    set({ accent: nextAccent });
    void persistShellPatch({ accent: nextAccent }).catch(get().setError);
  },
  setLocale: (next) => {
    const { preference, resolved } = resolveLocalePreference(next, get().systemLocale);
    set({ locale: preference, resolvedLocale: resolved });
    setRendererLocale(resolved);
    void persistShellPatch({ locale: preference }).catch(get().setError);
  },
  setAiLanguage: (next) => {
    const aiLanguage = parseAiLanguagePreference(next);
    set({ aiLanguage });
    void persistShellPatch({ aiLanguage }).catch(get().setError);
  },
  setSoundEnabled: (enabled) => {
    const soundEnabled = Boolean(enabled);
    set({ soundEnabled });
    void persistShellPatch({ soundEnabled }).catch(get().setError);
  },
  selectProfile: (profileId, model) => {
    const profile = get().profiles.find((p) => p.id === profileId);
    const models = profile ? profileModels(profile.config) : [];
    const nextModel = model && models.includes(model) ? model : model || profile?.config.model || '';
    const nextSelectedModels =
      !get().multiModelEnabled && profileId && nextModel
        ? [{ profileId, model: nextModel }]
        : get().selectedModels;
    set({ profileId, selectedModel: nextModel, selectedModels: nextSelectedModels });
    void persistShellPatch({
      profileId,
      selectedModel: nextModel,
      ...(get().multiModelEnabled ? {} : { selectedModels: nextSelectedModels }),
    }).catch(get().setError);
  },
  setMultiModelEnabled: (enabled) => {
    const state = get();
    const fallback =
      state.profileId && state.selectedModel
        ? { profileId: state.profileId, model: state.selectedModel }
        : null;
    const sanitized = sanitizeSelectedModels(state.selectedModels, state.profiles, fallback);
    if (enabled) {
      set({ multiModelEnabled: true, selectedModels: sanitized });
      void persistShellPatch({ multiModelEnabled: true, selectedModels: sanitized }).catch(state.setError);
      return;
    }
    const primary = sanitized[0] ?? fallback;
    const nextProfileId = primary?.profileId ?? state.profileId;
    const nextModel = primary?.model ?? state.selectedModel;
    const nextSelected = primary ? [primary] : [];
    set({
      multiModelEnabled: false,
      profileId: nextProfileId,
      selectedModel: nextModel,
      selectedModels: nextSelected,
    });
    void persistShellPatch({
      multiModelEnabled: false,
      profileId: nextProfileId,
      selectedModel: nextModel,
      selectedModels: nextSelected,
    }).catch(state.setError);
  },
  toggleModelSelection: (profileId, model) => {
    const state = get();
    const fallback =
      state.profileId && state.selectedModel
        ? { profileId: state.profileId, model: state.selectedModel }
        : null;
    const current = sanitizeSelectedModels(state.selectedModels, state.profiles, fallback);
    const { next, status } = toggleSelectedModel(current, { profileId, model });
    if (status === 'min_one' || status === 'max_reached') {
      return status;
    }
    const primary = next[0] ?? fallback;
    const nextProfileId = primary?.profileId ?? state.profileId;
    const nextModel = primary?.model ?? state.selectedModel;
    set({
      selectedModels: next,
      profileId: nextProfileId,
      selectedModel: nextModel,
    });
    void persistShellPatch({
      selectedModels: next,
      profileId: nextProfileId,
      selectedModel: nextModel,
    }).catch(state.setError);
    return status;
  },
  removeModelSelection: (profileId, model) => get().toggleModelSelection(profileId, model),
  saveExclusions: async (patterns) => {
    const cleaned = patterns.map((s) => s.trim()).filter(Boolean);
    await call(window.collate.settings.set({ key: 'exclusions', value: cleaned }));
    set({ exclusions: cleaned });
  },
  loadSkills: async () => {
    set({ skills: await call(window.collate.skills.list({})) });
  },
  loadMarketplace: async (options) => {
    if (!window.collate.skills?.marketplaceList) return;
    const beginRefresh = () => {
      marketplaceRefreshInFlight += 1;
      set({ marketplaceRefreshing: true });
    };
    const endRefresh = () => {
      marketplaceRefreshInFlight = Math.max(0, marketplaceRefreshInFlight - 1);
      set({ marketplaceRefreshing: marketplaceRefreshInFlight > 0 });
    };

    if (options?.forceRefresh) {
      const seq = ++marketplaceSeq;
      beginRefresh();
      try {
        const res = await call(window.collate.skills.marketplaceList({ mode: 'refresh' }));
        if (seq === marketplaceSeq) {
          set({ marketplaceCatalog: res, marketplaceLoading: false });
        }
      } catch (e) {
        if (seq === marketplaceSeq) {
          set({ marketplaceLoading: false });
        }
        throw e;
      } finally {
        endRefresh();
      }
      return;
    }

    const existing = get().marketplaceCatalog;
    const runBackgroundRefresh = async () => {
      const refreshSeqId = ++marketplaceSeq;
      beginRefresh();
      try {
        // 后台 SWR 刷新使用 mode: 'auto'，复用后端 Singleflight 与多窗口刚刷新的新鲜缓存。
        const refreshed = await call(window.collate.skills.marketplaceList({ mode: 'auto' }));
        if (refreshSeqId === marketplaceSeq) {
          set({ marketplaceCatalog: refreshed, marketplaceLoading: false });
        }
      } catch {
        // 静默后台刷新失败不覆盖已展示的本地缓存/快照。
      } finally {
        endRefresh();
      }
    };

    if (!existing) {
      const cachedSeq = ++marketplaceSeq;
      set({ marketplaceLoading: true });
      let cached: MarketplaceCatalogResponse;
      try {
        cached = await call(window.collate.skills.marketplaceList({ mode: 'cached' }));
      } catch (e) {
        if (cachedSeq === marketplaceSeq) set({ marketplaceLoading: false });
        throw e;
      }
      if (cachedSeq !== marketplaceSeq) return;
      set({ marketplaceCatalog: cached, marketplaceLoading: false });
      if (isMarketplaceCatalogStale(cached)) {
        await runBackgroundRefresh();
      }
      return;
    }

    if (isMarketplaceCatalogStale(existing) && !get().marketplaceRefreshing) {
      await runBackgroundRefresh();
    }
  },
  installMarketplaceSkill: (itemId, options) => {
    const existing = inFlightMarketplaceInstalls.get(itemId);
    if (existing) return existing;
    const task = (async () => {
      set((s) => ({ installingCatalogIds: { ...s.installingCatalogIds, [itemId]: true } }));
      try {
        let skill: Skill;
        try {
          skill = await call(window.collate.skills.marketplaceInstall({ itemId }));
        } catch (e) {
          if (!options?.silent) {
            get().notify('error', formatAppError(e, i18n.t));
          }
          throw e;
        }
        try {
          await get().loadSkills();
        } catch {
          // 安装已落盘成功；若刷新技能列表短暂失败，先将返回的技能乐观合入状态，不误报安装失败。
          set((s) => ({
            skills: s.skills.some((existing) => existing.id === skill.id) ? s.skills : [...s.skills, skill],
          }));
        }
        if (!options?.silent) {
          get().notify('success', i18n.t('settings:skills.marketplace.installedToast', { name: skill.name }));
        }
        return skill;
      } finally {
        inFlightMarketplaceInstalls.delete(itemId);
        set((s) => {
          const next = { ...s.installingCatalogIds };
          delete next[itemId];
          return { installingCatalogIds: next };
        });
      }
    })();
    inFlightMarketplaceInstalls.set(itemId, task);
    return task;
  },
  importSkill: async (params) => {
    const skill = await call(window.collate.skills.import(params));
    await get().loadSkills();
    return skill;
  },
  createSkill: async (params) => {
    const skill = await call(window.collate.skills.create(params));
    await get().loadSkills();
    return skill;
  },
  updateSkill: async (params) => {
    const skill = await call(window.collate.skills.update(params));
    await get().loadSkills();
    return skill;
  },
  pullSkill: async (id) => {
    const skill = await call(window.collate.skills.pull({ skillId: id }));
    await get().loadSkills();
    return skill;
  },
  removeSkill: async (id) => {
    await call(window.collate.skills.remove({ skillId: id }));
    await get().loadSkills();
  },
  toggleSkill: async (id, enabled) => {
    await call(window.collate.skills.toggle({ skillId: id, enabled }));
    await get().loadSkills();
  },
  persistShell: (patch) => persistShellPatch(patch),
  persist: () => {
    clearTimeout(persistTimer);
    persistTimer = undefined;
    const { activeId, workspaceUi, drafts, repoLists, repositories } = get();
    // 空白窗口不覆写任何工作空间 UI 或草稿；多窗口下按当前 activeId 作用域提交局部补丁，杜绝互踩。
    if (!activeId) return persistence;
    const activeRepos = repoLists[activeId] ?? repositories;
    const ownedRepoIds = new Set(activeRepos.map((r) => r.id));
    const scopedDrafts = Object.fromEntries(
      Object.entries(drafts)
        .filter(([repoId]) => ownedRepoIds.has(repoId))
        .map(([id, d]) => [
          id,
          {
            text: d.generating && d.previousText !== undefined ? d.previousText : d.text,
            version: d.version,
            edit: d.edit,
          },
        ]),
    );
    const currentUi = workspaceUi[activeId];
    const save = async () => {
      await call(
        window.collate.settings.set({
          key: 'workspaceUi',
          value: {
            workspaceId: activeId,
            ...(currentUi ? { ui: currentUi } : {}),
            drafts: scopedDrafts,
          },
        }),
      );
    };
    persistence = persistence.catch(() => {}).then(save);
    return persistence;
  },
  init: async () => {
    try {
      const [capabilities, workspaces, openedWorkspaces, profiles, shell, ui, savedExclusions] =
        await Promise.all([
          call(window.collate.app.capabilities({})),
          call(window.collate.workspace.list({})),
          call(window.collate.workspace.opened({})),
          call(window.collate.profiles.list({})),
          call(window.collate.settings.get({ key: 'shell' })),
          call(window.collate.settings.get({ key: 'workspaceUi' })),
          call(window.collate.settings.get({ key: 'exclusions' })),
        ]);
      // 技能注册表损坏不应拖垮整个启动流程；单独加载并保留错误提示。
      const skills = await call(window.collate.skills.list({})).catch((error: unknown) => {
        get().setError(error);
        return [] as Skill[];
      });
      const trustedRecords = window.collate.trust?.list
        ? await call(window.collate.trust.list({})).catch(() => [])
        : [];
      const trustedRepoIds = trustedRecords.map((item) => item.commonDirIdentity);
      const saved = (shell ?? {}) as Partial<
        Pick<
          State,
          | 'activeId'
          | 'theme'
          | 'accent'
          | 'soundEnabled'
          | 'profileId'
          | 'selectedModel'
          | 'multiModelEnabled'
          | 'selectedModels'
        >
      > & { lastClosedWorkspaceId?: string; locale?: unknown; aiLanguage?: unknown };
      const savedUi = (ui ?? {}) as {
        workspaces?: Record<string, WorkspaceUI>;
        drafts?: Record<string, EditorDraft>;
      };
      const { preference: nextLocale, resolved: nextResolvedLocale } = resolveLocalePreference(
        saved.locale,
        get().systemLocale,
      );
      const nextAiLanguage = parseAiLanguagePreference(saved.aiLanguage);
      const nextSoundEnabled = Boolean(saved.soundEnabled);
      setRendererLocale(nextResolvedLocale);
      const nextProfileId = profiles.some((p) => p.id === saved.profileId)
        ? saved.profileId!
        : (profiles[0]?.id ?? '');
      const chosenProfile = profiles.find((p) => p.id === nextProfileId);
      const allowedModels = chosenProfile ? profileModels(chosenProfile.config) : [];
      const nextModel =
        saved.selectedModel && allowedModels.includes(saved.selectedModel)
          ? saved.selectedModel
          : (chosenProfile?.config.model ?? '');
      const nextMultiEnabled = Boolean(saved.multiModelEnabled);
      const nextSelectedModels = sanitizeSelectedModels(
        saved.selectedModels,
        profiles,
        nextProfileId && nextModel ? { profileId: nextProfileId, model: nextModel } : null,
      );
      const visibleWorkspaces = workspaces.filter((w) => !w.forgotten);
      const bootMode = window.collate?.initialMode;
      const bootWorkspaceId = window.collate?.initialWorkspaceId;
      let nextActiveId = '';
      if (bootMode !== 'empty') {
        const preferred =
          (bootWorkspaceId && visibleWorkspaces.some((w) => w.id === bootWorkspaceId)
            ? bootWorkspaceId
            : null) ??
          (saved.lastClosedWorkspaceId && visibleWorkspaces.some((w) => w.id === saved.lastClosedWorkspaceId)
            ? saved.lastClosedWorkspaceId
            : null) ??
          (saved.activeId && visibleWorkspaces.some((w) => w.id === saved.activeId) ? saved.activeId : null);
        nextActiveId =
          preferred ??
          visibleWorkspaces.find((w) => w.origin !== 'cli')?.id ??
          visibleWorkspaces[0]?.id ??
          '';
      }
      const exclusions =
        Array.isArray(savedExclusions) && savedExclusions.every((v) => typeof v === 'string')
          ? savedExclusions
          : (chosenProfile?.config.exclusions ?? [...DEFAULT_EXCLUSIONS]);
      const nextTheme = resolveTheme(saved.theme);
      const nextAccent = resolveAccent(saved.accent);
      syncDocumentAppearance(nextTheme, nextAccent);
      const cachedRepos = nextActiveId ? get().repoLists[nextActiveId] : undefined;
      set({
        capabilities,
        workspaces,
        openedWorkspaces: openedWorkspaces ?? {},
        profiles,
        skills,
        trustedRepoIds,
        exclusions,
        theme: nextTheme,
        accent: nextAccent,
        locale: nextLocale,
        resolvedLocale: nextResolvedLocale,
        aiLanguage: nextAiLanguage,
        soundEnabled: nextSoundEnabled,
        profileId: nextProfileId,
        selectedModel: nextModel,
        multiModelEnabled: nextMultiEnabled,
        selectedModels: nextSelectedModels,
        activeId: nextActiveId,
        repositories: cachedRepos ?? [],
        reposLoading: Boolean(nextActiveId && !cachedRepos),
        workspaceUi: sanitizePersistedWorkspaceUi(savedUi.workspaces),
        drafts: sanitizePersistedDrafts(savedUi.drafts),
        ready: true,
      });
      if (nextActiveId) {
        try {
          await get().refresh();
        } finally {
          if (get().activeId === nextActiveId) set({ reposLoading: false });
        }
      }
    } catch (error) {
      set({ ready: true });
      get().setError(error);
    }
  },
  refresh: async (repoId, options) => {
    const workspaceId = get().activeId;
    if (!workspaceId) return;
    const seq = ++refreshSeq;
    latestTaskRefreshSeq.set(workspaceId, seq);
    latestRepoRefreshSeq.set(workspaceId, seq);
    let [repositories, tasks] = await Promise.all([
      call(window.collate.repository.list({ workspaceId })),
      call(window.collate.reviews.tasks({ workspaceId })),
    ]);
    if (get().activeId !== workspaceId) return;
    const isLatestTasks = () => seq >= (latestTaskRefreshSeq.get(workspaceId) ?? 0);
    const isLatestRepos = () => seq >= (latestRepoRefreshSeq.get(workspaceId) ?? 0);

    const applyRepositoryList = (nextRepos: Repository[]) => {
      if (!isLatestRepos()) {
        if (isLatestTasks()) {
          set((s) => ({ tasks: { ...s.tasks, [workspaceId]: tasks } }));
        }
        return;
      }
      const activeIds = new Set(nextRepos.map((item) => item.id));
      const previousWorkspaceRepos = get().repoLists[workspaceId] ?? get().repositories;
      const removedIds = previousWorkspaceRepos.map((item) => item.id).filter((id) => !activeIds.has(id));
      set((s) => {
        const statuses = { ...s.statuses };
        const operations = { ...s.operations };
        const statusErrors = { ...s.statusErrors };
        for (const id of removedIds) {
          delete statuses[id];
          delete operations[id];
        }
        for (const id of Object.keys(statusErrors)) {
          if (!activeIds.has(id)) delete statusErrors[id];
        }
        return {
          repositories: nextRepos,
          repoLists: { ...s.repoLists, [workspaceId]: nextRepos },
          ...(isLatestTasks() ? { tasks: { ...s.tasks, [workspaceId]: tasks } } : {}),
          statuses,
          operations,
          statusErrors,
          reposLoading: false,
        };
      });
      for (const toast of get().toasts) {
        const match = toast.id.match(/^(?:status|conflict|unsupported):(.+)$/);
        if (match && !activeIds.has(match[1])) get().dismissToast(toast.id);
      }
    };

    // 仓库列表来自 SQLite（无 git 子进程，且 core 已自动裁剪磁盘上已删除的仓库），先落地：
    // 首次切换时卡片立即出现，每张卡片自带"读取中…"占位，git 状态随后填充；缓存命中时这一步只是就地核对。
    applyRepositoryList(repositories);
    // 审查期间仅需同步任务列表兜底时，跳过每仓 git.status / getDraft / operations.list。
    if (options?.skipRepoDetails) return;

    // 只刷新指定仓库时（暂存/取消暂存之后），不必等其它仓库的状态；多仓时限制并发度，避免 3×N IPC 洪峰。
    const targets = repoId ? repositories.filter((item) => item.id === repoId) : repositories;
    let details = await mapWithConcurrency(targets, REFRESH_REPO_CONCURRENCY, async (repository) => {
      const [status, draft, operations] = await Promise.all([
        window.collate.git.status({ repoId: repository.id }),
        call(window.collate.messages.getDraft({ repoId: repository.id })),
        call(window.collate.operations.list({ repoId: repository.id })),
      ]);
      return { repository, status, draft, operations };
    });
    if (get().activeId !== workspaceId) return;

    // 竞态兜底：若某仓库恰好在 repository.list 与 git.status 之间从磁盘被删除，
    // 复核一次列表；若 core 已自动裁剪，则直接移出列表而不误报“仓库不可用”。
    if (details.some(({ status }) => !status.ok && status.error.code === 'REPOSITORY_UNAVAILABLE')) {
      repositories = await call(window.collate.repository.list({ workspaceId }));
      if (get().activeId !== workspaceId) return;
      const survivingIds = new Set(repositories.map((item) => item.id));
      if (details.some(({ repository }) => !survivingIds.has(repository.id))) {
        applyRepositoryList(repositories);
        details = details.filter(({ repository }) => survivingIds.has(repository.id));
      }
    }

    const knownErrors = get().statusErrors;
    const previousStatuses = get().statuses;
    const freshErrors = details.filter(
      ({ repository, status }) =>
        !status.ok &&
        !isGitUnavailable(status.error.code) &&
        knownErrors[repository.id] !== formatAppError(status.error, i18n.t),
    );

    // 一次性写入。之前每个仓库要 set 三到四次，每次 set 都会重渲染整个工作台，
    // 多仓库时感知延迟被放大到几秒。
    set((s) => {
      const statuses = { ...s.statuses };
      const drafts = { ...s.drafts };
      const operations = { ...s.operations };
      const statusErrors = { ...s.statusErrors };
      for (const { repository, status, draft, operations: listed } of details) {
        const latest = listed.find((op) => !['stage', 'unstage'].includes(op.kind));
        if (latest && (!operations[repository.id] || latest.updatedAt >= operations[repository.id].updatedAt))
          operations[repository.id] = latest;
        if (status.ok) {
          const prior = statuses[repository.id];
          if (
            !prior ||
            prior.coreSessionId !== status.result.coreSessionId ||
            prior.revision <= status.result.revision
          )
            statuses[repository.id] = status.result;
          delete statusErrors[repository.id];
        } else if (!isGitUnavailable(status.error.code)) {
          statusErrors[repository.id] = formatAppError(status.error, i18n.t);
        }
        if (draft) {
          const existing = drafts[repository.id];
          drafts[repository.id] = existing
            ? { ...existing, version: Math.max(existing.version, draft.editVersion) }
            : { text: draft.text, version: draft.editVersion, edit: 0 };
        }
      }
      return {
        ...(isLatestRepos()
          ? {
              repositories,
              repoLists: { ...s.repoLists, [workspaceId]: repositories },
            }
          : {}),
        ...(isLatestTasks() ? { tasks: { ...s.tasks, [workspaceId]: tasks } } : {}),
        statuses,
        drafts,
        operations,
        statusErrors,
      };
    });

    // 合并冲突与不支持的 Git 特性以前是仓库卡片里的内联提示条，现在同样走通知栈。
    const fresh = new Set(freshErrors.map(({ repository }) => repository.id));
    for (const { repository, status } of details) {
      if (!status.ok) {
        if (!isGitUnavailable(status.error.code) && fresh.has(repository.id))
          get().notify('error', formatAppError(status.error, i18n.t), {
            id: `status:${repository.id}`,
            title: i18n.t('workbench:changes.repoUnavailableTitle', { name: repository.displayName }),
            ttl: 0,
          });
        continue;
      }
      get().dismissToast(`status:${repository.id}`);
      const conflicted = status.result.indexConflict;
      if (conflicted && !previousStatuses[repository.id]?.indexConflict)
        get().notify('warning', i18n.t('workbench:changes.conflictMessage'), {
          id: `conflict:${repository.id}`,
          title: i18n.t('workbench:changes.conflictTitle', { name: repository.displayName }),
          ttl: 0,
        });
      if (!conflicted) get().dismissToast(`conflict:${repository.id}`);
      if (repository.unsupportedFeatures.length && !announcedFeatures.has(repository.id)) {
        announcedFeatures.add(repository.id);
        const sep = get().resolvedLocale === 'en' ? ', ' : '、';
        get().notify(
          'warning',
          i18n.t('workbench:changes.unsupportedMessage', {
            features: repository.unsupportedFeatures.join(sep),
          }),
          {
            id: `unsupported:${repository.id}`,
            title: i18n.t('workbench:changes.unsupportedTitle', { name: repository.displayName }),
          },
        );
      }
    }
  },
  open: async () => {
    const result = await call(window.collate.workspace.open({}));
    if (!result || result.closedCurrentWindow) return;
    const workspaces = await call(window.collate.workspace.list({}));
    set({ workspaces });
    // 目标目录已在另一个窗口打开：Rust 侧已将其置顶，当前非空窗口保持原工作空间不变。
    if (result.focusedExisting) return;
    flushPendingPersist();
    const activeId = result.workspaceId;
    const cached = get().repoLists[activeId];
    set({
      activeId,
      repositories: cached ?? [],
      reposLoading: !cached,
      statusErrors: {},
    });
    for (const toast of get().toasts) if (/^(status|conflict):/.test(toast.id)) get().dismissToast(toast.id);
    try {
      await get().refresh();
    } finally {
      if (get().activeId === activeId) set({ reposLoading: false });
    }
    // 扫描限制（跳过 node_modules、深度上限等）属于正常结果，不是错误：
    // 用一条可滚动的警告通知列出，不再在左栏底部常驻提示条。
    const discovery = result.discovery;
    const limitations = discovery && !discovery.complete ? discovery.limitations : [];
    if (limitations.length)
      get().notify(
        'warning',
        limitations.map((item) => `· ${formatDiscoveryLimitation(item, i18n.t)}`).join('\n'),
        {
          id: 'scan',
          title: i18n.t('workbench:rail.scanLimitationsTitle', { count: limitations.length }),
          ttl: 12000,
        },
      );
    const openErrCode =
      typeof result.error === 'object' &&
      result.error !== null &&
      'code' in result.error &&
      typeof (result.error as { code?: unknown }).code === 'string'
        ? (result.error as { code: string }).code
        : '';
    if (result.error && !isGitUnavailable(openErrCode)) get().setError(result.error);
  },
  activate: async (activeId) => {
    const claim = await call(window.collate.workspace.activate({ workspaceId: activeId }));
    // 目标工作空间已在另一窗口打开：Rust 侧已置顶该窗口（若本窗口为空白窗口也已安排关闭）。
    if (claim.closedCurrentWindow || claim.focusedExisting) return;
    flushPendingPersist();
    // 切换立即生效：命中缓存直接呈现上次的仓库列表（状态按 repoId 全局保留，零重载感），
    // 首次访问则先显示 loading，仓库列表与状态在后台填充。
    const cached = get().repoLists[activeId];
    set({
      activeId,
      repositories: cached ?? [],
      reposLoading: !cached,
      statusErrors: {},
    });
    // 仓库级常驻提示属于上一个工作空间，切换时一并收起，避免右下角堆着看不见的仓库。
    for (const toast of get().toasts) if (/^(status|conflict):/.test(toast.id)) get().dismissToast(toast.id);
    try {
      await get().refresh();
    } finally {
      if (get().activeId === activeId) set({ reposLoading: false });
    }
  },
  forgetWorkspace: async (workspaceId) => {
    await call(window.collate.workspace.forget({ workspaceId }));
    const [workspaces, openedWorkspaces] = await Promise.all([
      call(window.collate.workspace.list({})),
      call(window.collate.workspace.opened({})),
    ]);
    get().clearSessionFailure(workspaceId);
    set({ workspaces, openedWorkspaces: openedWorkspaces ?? {} });
    if (get().activeId === workspaceId) {
      const label = get().windowLabel;
      const next =
        workspaces.find(
          (w) =>
            !w.forgotten &&
            w.origin !== 'cli' &&
            (!openedWorkspaces?.[w.id] || openedWorkspaces[w.id] === label),
        ) ??
        workspaces.find(
          (w) => !w.forgotten && (!openedWorkspaces?.[w.id] || openedWorkspaces[w.id] === label),
        );
      if (next) {
        await get().activate(next.id);
      } else {
        flushPendingPersist();
        set({ activeId: '', repositories: [], reposLoading: false, statusErrors: {} });
      }
    }
    get().notify('success', i18n.t('workbench:workspace.forgottenToast'));
  },
  pinWorkspace: async (workspaceId) => {
    await call(window.collate.workspace.pin({ workspaceId }));
    const workspaces = await call(window.collate.workspace.list({}));
    set({ workspaces });
    get().notify('success', i18n.t('workbench:workspace.pinnedToast'));
  },
  syncTrustedRepos: async () => {
    if (!window.collate.trust?.list) return;
    const records = await call(window.collate.trust.list({}));
    set({ trustedRepoIds: records.map((item) => item.commonDirIdentity) });
  },
  setWorkspaceTrust: async (workspaceId, trusted) => {
    await call(window.collate.workspace.setTrust({ workspaceId, trusted }));
    await get().syncTrustedRepos();
    get().notify(
      'success',
      trusted
        ? i18n.t('workbench:workspace.trustedEnabledToast')
        : i18n.t('workbench:workspace.trustedDisabledToast'),
    );
  },
  revealWorkspace: async (workspaceId) => {
    await call(window.collate.workspace.reveal({ workspaceId }));
  },
  applySettingsChanged: (key, value) => {
    if (key === 'shell' && isPlainRecord(value)) {
      const state = get();
      const nextTheme = resolveTheme(value.theme);
      const nextAccent = resolveAccent(value.accent);
      const { preference: nextLocale, resolved: nextResolvedLocale } = resolveLocalePreference(
        value.locale,
        state.systemLocale,
      );
      const nextAiLanguage = parseAiLanguagePreference(value.aiLanguage);
      const nextSoundEnabled =
        typeof value.soundEnabled === 'boolean' ? value.soundEnabled : state.soundEnabled;
      const savedProfileId = typeof value.profileId === 'string' ? value.profileId : state.profileId;
      const nextProfileId = state.profiles.some((p) => p.id === savedProfileId)
        ? savedProfileId
        : state.profileId;
      const chosenProfile = state.profiles.find((p) => p.id === nextProfileId);
      const allowedModels = chosenProfile ? profileModels(chosenProfile.config) : [];
      const savedModel = typeof value.selectedModel === 'string' ? value.selectedModel : state.selectedModel;
      const nextModel =
        savedModel && allowedModels.includes(savedModel)
          ? savedModel
          : (chosenProfile?.config.model ?? state.selectedModel);
      const nextMultiEnabled =
        typeof value.multiModelEnabled === 'boolean' ? value.multiModelEnabled : state.multiModelEnabled;
      const nextSelectedModels =
        value.selectedModels !== undefined
          ? sanitizeSelectedModels(
              value.selectedModels,
              state.profiles,
              nextProfileId && nextModel ? { profileId: nextProfileId, model: nextModel } : null,
            )
          : sanitizeSelectedModels(
              state.selectedModels,
              state.profiles,
              nextProfileId && nextModel ? { profileId: nextProfileId, model: nextModel } : null,
            );
      syncDocumentAppearance(nextTheme, nextAccent);
      if (nextResolvedLocale !== state.resolvedLocale) {
        setRendererLocale(nextResolvedLocale);
      }
      set({
        theme: nextTheme,
        accent: nextAccent,
        locale: nextLocale,
        resolvedLocale: nextResolvedLocale,
        aiLanguage: nextAiLanguage,
        soundEnabled: nextSoundEnabled,
        profileId: nextProfileId,
        selectedModel: nextModel,
        multiModelEnabled: nextMultiEnabled,
        selectedModels: nextSelectedModels,
      });
      return;
    }
    if (key === 'exclusions' && Array.isArray(value) && value.every((v) => typeof v === 'string')) {
      set({ exclusions: value });
      return;
    }
    if (key === 'capabilities' && isPlainRecord(value)) {
      set({ capabilities: value as unknown as Capabilities });
    }
  },
  syncProfiles: async () => {
    const profiles = await call(window.collate.profiles.list({}));
    const state = get();
    const nextProfileId = profiles.some((p) => p.id === state.profileId)
      ? state.profileId
      : (profiles[0]?.id ?? '');
    const chosenProfile = profiles.find((p) => p.id === nextProfileId);
    const allowedModels = chosenProfile ? profileModels(chosenProfile.config) : [];
    const nextModel =
      state.selectedModel && allowedModels.includes(state.selectedModel)
        ? state.selectedModel
        : (chosenProfile?.config.model ?? '');
    const nextSelectedModels = sanitizeSelectedModels(
      state.selectedModels,
      profiles,
      nextProfileId && nextModel ? { profileId: nextProfileId, model: nextModel } : null,
    );
    set({
      profiles,
      profileId: nextProfileId,
      selectedModel: nextModel,
      selectedModels: nextSelectedModels,
    });
  },
  syncSkills: async () => {
    set({ skills: await call(window.collate.skills.list({})) });
  },
  syncWorkspaces: async () => {
    const workspaces = await call(window.collate.workspace.list({}));
    const activeId = get().activeId;
    const stillVisible = !activeId || workspaces.some((w) => w.id === activeId && !w.forgotten);
    if (stillVisible) {
      set({ workspaces });
    } else {
      flushPendingPersist();
      set({ workspaces, activeId: '', repositories: [], reposLoading: false, statusErrors: {} });
    }
  },
  setOpenedWorkspaces: (openedWorkspaces) => set({ openedWorkspaces }),
  saveDraft: (repoId) => {
    const prev = draftSaveQueues.get(repoId) ?? Promise.resolve();
    const task = prev.then(async () => {
      const state = get();
      const draft = state.drafts[repoId];
      if (!draft) throw new Error(i18n.t('workbench:composer.enterMessageError'));
      const saved = await call(
        window.collate.messages.save({
          workspaceId: state.activeId,
          repoId,
          text: draft.text,
          expectedEditVersion: draft.version,
        }),
      );
      set((s) => ({
        drafts: { ...s.drafts, [repoId]: { ...s.drafts[repoId], version: saved.editVersion } },
      }));
      await get().persist();
      return saved;
    });
    const tail = task.then(
      () => undefined,
      () => undefined,
    );
    const cleanup = tail.then(() => {
      if (draftSaveQueues.get(repoId) === cleanup) draftSaveQueues.delete(repoId);
    });
    draftSaveQueues.set(repoId, cleanup);
    return task;
  },
}));

export function dateTime(value: string) {
  const date = new Date(value);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}
export function shortDateTime(value: string, now = new Date()) {
  const date = new Date(value);
  const pad = (n: number) => String(n).padStart(2, '0');
  const mdhm = `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
  return date.getFullYear() === now.getFullYear() ? mdhm : `${date.getFullYear()}-${mdhm}`;
}
export function stagedRepositories() {
  const state = useApp.getState();
  return state.repositories.filter((r) =>
    state.statuses[r.id]?.entries.some((e) => e.indexStatus !== '.' && !['?', '!'].includes(e.indexStatus)),
  );
}
