import {
  Activity,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import {
  AlertTriangle,
  ArrowDown,
  ArrowDownToLine,
  ArrowLeft,
  ArrowUp,
  BookOpen,
  Check,
  ChevronRight,
  ChevronsDownUp,
  Copy,
  Download,
  Eye,
  EyeOff,
  FileCode2,
  FileText,
  Files,
  Folder,
  FolderGit2,
  FolderOpen,
  FolderTree,
  GitBranch,
  GitCommitHorizontal,
  History,
  Minus,
  Moon,
  MoreHorizontal,
  PanelLeft,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Settings2,
  ShieldCheck,
  Sparkles,
  Square,
  Sun,
  Upload,
  X,
} from 'lucide-react';
import type { ParamsMap } from '../shared/api';
import { formatAppError } from '../shared/i18n';
import { BUILTIN_DEPENDENCY_SECURITY_SKILL_ID } from '../shared/rules';
import type {
  ChangeEntry,
  CodebaseReviewSelection,
  CodebaseTargetKind,
  CommitReviewSelection,
  GitOperation,
  PreviewTarget,
  Repository,
  RepositoryTree,
  SnapshotFile,
  Task,
  Report as ReportData,
} from '../shared/types';
import { profileModels } from '../shared/models';
import { i18n } from './i18n';
import {
  MOTION_EASE,
  REDUCED_FADE_MS,
  animatePopoverEnter,
  animatePopoverExit,
  applyFloatingIndicator,
  beginResizeDrag,
  cancelAnimations,
  computeFloatingMenuLayout,
  easeStandard,
  finishAnimations,
  isKeyboardModality,
  prefersReducedMotion,
  safeAnimate,
  scrollChildIntoViewX,
  usePresence,
  type FloatingMenuLayout,
} from './motion';
import { call, dateTime, resolveWorkspaceUi, useApp } from './state';
import { formatTokenCompact, formatUsageSummaryTitle, normalizeUsage } from './usage';
import { previewIdentity } from './components/Preview';
import { Collapsible } from './components/Collapsible';
import { DiffDrawer } from './components/DiffDrawer';
import { ScrollArea } from './components/ScrollArea';
import {
  ACTIVE_REVIEW_STATES,
  COMPOSER_DEFAULT_HEIGHT,
  COMPOSER_MIN_HEIGHT,
  MAX_MULTI_REVIEW_MODELS,
  MAX_SCOPE_PATHS_PER_REPO,
  POLL_BASE_MS,
  POLL_REVIEW_MS,
  activeSessionFailure,
  activeWorkspaceReviewTasks,
  addScopeTargets,
  applyMultiSelect,
  batchReusableSnapshotIds,
  buildChangeGroups,
  buildPushFailContext,
  clampComposerHeight,
  clearCommittedDrafts,
  consumeSettledSessionTasks,
  countSelectedDirectoryFiles,
  createSessionBatchTracker,
  directoryCoverage,
  encodeModelChoice,
  findScopeOverflowRepo,
  formatDuration,
  formatScopeChipLabels,
  fullPath,
  hasActiveReviewTask,
  isCodebaseReport,
  isCommitReport,
  isDirectoryScopePath,
  isPartiallyStaged,
  isPushFailedOperation,
  isStaged,
  isUntracked,
  isWorktreeChanged,
  needsProfileSettings,
  nextPollDelayMs,
  nextSessionFailures,
  positionContextMenu,
  pruneDeletedBatchReports,
  registerBatchResume,
  registerBatchRetry,
  removeScopeTargets,
  replaceScopeTargets,
  resolveActiveReportId,
  resolveBatchToolbarTabs,
  resolveBatchVisibleTasks,
  resolveCompletionSwitch,
  resolveComposerMaxHeight,
  resolveShiftAnchor,
  resolveSidebarStatusSummary,
  sanitizeSelectedModels,
  settleSessionBatchTask,
  shouldSuppressPreviewOnClick,
  showTitlebarBrand,
  showToolbarReviewButton,
  splitDisplayPath,
  stepComposerHeight,
  syncBatchTrackerTasks,
  syncDocumentAppearance,
  toggleDirectoryPrefix,
  touchReportKeepAlive,
  workspaceStatusSignature,
  type ExplorerScopeTarget,
  type PushFailContext,
  type ResetTarget,
  type SelectedReportRef,
  type SessionBatchTracker,
} from './workbench';
import { FileExplorer } from './components/FileExplorer';
import { HistoryPaneView, ReportHistory } from './components/Sidebar';
import { Markdown, Report } from './components/Report';
import { TokenUsagePill } from './components/TokenUsagePill';
import { BuiltInMultiAgentView, ElapsedTimer } from './components/AgentRunView';
import { RuleEditor, Settings, type SettingsTab } from './components/Settings';
import { PushFailModal, ResetConfirmModal } from './components/GitModals';
import { ConfirmDialogHost } from './components/ConfirmDialog';
import { ToastStack } from './components/Toast';
import { Select } from './components/Select';
import { Segmented } from './components/Segmented';
import { ModelPicker } from './components/ModelPicker';
import { WorkspaceSwitcher } from './components/WorkspaceSwitcher';

function opStateLabel(state: string, fallbackKey?: string) {
  return String(
    i18n.t(`workbench:opStates.${state}`, {
      defaultValue: fallbackKey ? String(i18n.t(fallbackKey)) : state,
    }),
  );
}

function repoTreeKey(repoId: string, source: 'working' | 'head', targetKind?: CodebaseTargetKind): string {
  const kind = targetKind ?? 'repository';
  const effectiveSource = kind === 'workspace' ? 'working' : source;
  return `${kind}:${repoId}:${effectiveSource}`;
}

const EMPTY_TASKS: never[] = [];

function CollateLogo({ size = 20, variant = 'app' }: { size?: number; variant?: 'app' | 'mark' }) {
  if (variant === 'mark') {
    return (
      <svg width={size} height={size} viewBox="118 118 780 780" fill="none" aria-hidden="true">
        <circle cx="424" cy="424" r="180" stroke="var(--ink)" strokeWidth="116" />
        <line
          x1="656"
          y1="656"
          x2="772"
          y2="772"
          stroke="var(--accent)"
          strokeWidth="116"
          strokeLinecap="round"
        />
      </svg>
    );
  }
  return (
    <svg width={size} height={size} viewBox="0 0 1024 1024" fill="none" aria-hidden="true">
      <rect width="1024" height="1024" rx="236" fill="#000000" />
      <rect
        x="8"
        y="8"
        width="1008"
        height="1008"
        rx="228"
        stroke="#ffffff"
        strokeOpacity="0.16"
        strokeWidth="14"
      />
      <circle cx="434" cy="434" r="224" fill="#ffffff" />
      <circle cx="434" cy="434" r="118" fill="#000000" />
      <path d="M 370 434 A 64 64 0 0 1 434 370" stroke="#e87a3d" strokeWidth="34" strokeLinecap="round" />
      <line x1="658" y1="658" x2="768" y2="768" stroke="#e87a3d" strokeWidth="108" strokeLinecap="round" />
    </svg>
  );
}

function repoName(repoId: string) {
  return (
    useApp.getState().repositories.find((repository) => repository.id === repoId)?.displayName ??
    i18n.t('workbench:changes.repoFallback')
  );
}

async function reconcileOperation(operation: GitOperation) {
  const state = useApp.getState();
  state.setBusy(operation.repoId, true);
  try {
    const result = await call(window.collate.operations.reconcile({ operationId: operation.id }));
    useApp.setState((s) => ({
      operations: { ...s.operations, [operation.repoId]: result.operation },
    }));
    await state.refresh(operation.repoId);
    const label = opStateLabel(result.operation.state);
    state.notify(result.operation.state === 'completed' ? 'success' : 'info', label, {
      id: `op:${result.operation.id}`,
      title: i18n.t('workbench:changes.reconcileTitle', { name: repoName(operation.repoId) }),
    });
  } catch (e) {
    state.setError(e);
  } finally {
    state.setBusy(operation.repoId, false);
  }
}

const STATUS_KIND: Record<string, string> = {
  M: 'modified',
  A: 'added',
  D: 'deleted',
  R: 'renamed',
  C: 'added',
  U: 'conflict',
  '?': 'untracked',
  '!': 'ignored',
};

function glyphOf(entry: ChangeEntry, staged: boolean) {
  const raw = entry.conflict ? 'U' : staged ? entry.indexStatus : entry.worktreeStatus;
  const letter = raw === '?' ? 'U' : raw;
  return { letter, kind: STATUS_KIND[raw] ?? 'modified' };
}

function RepositoryChanges({
  repository,
  preview,
  query = '',
  platform,
  open,
  closePreview,
  onSelectRepo,
  inReviewScope = false,
  onAddRepoReview,
  onRemoveRepoReview,
  onPushFailed,
  onPushSucceeded,
  onRequestReset,
  onStagingChanged,
}: {
  repository: Repository;
  preview: PreviewTarget | null;
  query?: string;
  platform: string;
  open: (target: PreviewTarget) => void;
  closePreview: () => void;
  onSelectRepo: (repoId: string) => void;
  inReviewScope?: boolean;
  onAddRepoReview: (repo: Repository) => void;
  onRemoveRepoReview: (repoId: string) => void;
  onPushFailed: (context: PushFailContext) => void;
  onPushSucceeded: (repoId: string) => void;
  onRequestReset: (repo: Repository, mode: 'soft' | 'hard') => void;
  onStagingChanged: () => void;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const status = useApp((s) => s.statuses[repository.id]);
  const statusError = useApp((s) => s.statusErrors[repository.id]);
  const busy = useApp((s) => Boolean(s.busy[repository.id]));
  const closing = useApp((s) => s.closing);
  const [collapsed, setCollapsed] = useState(false);
  const [menu, setMenu] = useState(false);
  const [repoContextMenu, setRepoContextMenu] = useState<{ x: number; y: number } | null>(null);
  const [pullChoice, setPullChoice] = useState(false);
  const [selection, setSelection] = useState<{ keys: Set<string>; anchor: string | null }>({
    keys: new Set(),
    anchor: null,
  });
  const selectedKeys = selection.keys;
  const [fileMenu, setFileMenu] = useState<{
    x: number;
    y: number;
    group: 'index' | 'worktree' | 'untracked';
    entry: ChangeEntry;
  } | null>(null);
  // 分组折叠状态（参考 dsh-git-panel）：每张仓库卡片各自记忆，缺省全部展开。
  const [collapsedGroups, setCollapsedGroups] = useState<Set<'index' | 'worktree' | 'untracked'>>(new Set());
  const menuRef = useRef<HTMLDivElement>(null);
  const menuTriggerRef = useRef<HTMLButtonElement>(null);
  const menuPopRef = useRef<HTMLDivElement>(null);
  const menuHoverPillRef = useRef<HTMLSpanElement>(null);
  const menuViaKbdRef = useRef(false);
  const menuAnimsRef = useRef<Animation[]>([]);
  const menuGenRef = useRef(0);
  const [repoMenuLayout, setRepoMenuLayout] = useState<FloatingMenuLayout | null>(null);
  const repoMenuLayoutRef = useRef<FloatingMenuLayout | null>(null);
  const repoMenuPresence = usePresence(menu, 220);

  const repoContextMenuRef = useRef<HTMLDivElement>(null);
  const repoCtxAnimsRef = useRef<Animation[]>([]);
  const repoCtxGenRef = useRef(0);
  const [lastRepoCtx, setLastRepoCtx] = useState<{ x: number; y: number } | null>(null);
  const repoCtxPresence = usePresence(Boolean(repoContextMenu), 200);

  const fileMenuRef = useRef<HTMLDivElement>(null);
  const fileMenuAnimsRef = useRef<Animation[]>([]);
  const fileMenuGenRef = useRef(0);
  const [lastFileMenu, setLastFileMenu] = useState<{
    x: number;
    y: number;
    group: 'index' | 'worktree' | 'untracked';
    entry: ChangeEntry;
  } | null>(null);
  const fileMenuPresence = usePresence(Boolean(fileMenu), 200);

  const repoBodyRef = useRef<HTMLDivElement>(null);
  const flipPrevRef = useRef<{ rows: Map<string, number>; groups: Map<string, number>; ready: boolean }>({
    rows: new Map(),
    groups: new Map(),
    ready: false,
  });
  const ctrlMouseDownRef = useRef<string | null>(null);

  if (repoContextMenu && repoContextMenu !== lastRepoCtx) {
    setLastRepoCtx(repoContextMenu);
  }
  if (fileMenu && fileMenu !== lastFileMenu) {
    setLastFileMenu(fileMenu);
  }

  const syncRepoMenuLayout = useCallback(() => {
    const triggerEl = menuTriggerRef.current;
    if (!triggerEl) return null;
    const pop = menuPopRef.current;
    const measured = pop
      ? { width: pop.offsetWidth || 184, height: pop.scrollHeight + 2 }
      : { width: 184, height: 220 };
    const next = computeFloatingMenuLayout(
      triggerEl.getBoundingClientRect(),
      { width: window.innerWidth, height: window.innerHeight },
      measured,
      { align: 'right', minWidth: 176, maxWidth: 240 },
    );
    repoMenuLayoutRef.current = next;
    setRepoMenuLayout(next);
    return next;
  }, []);

  useEffect(() => {
    if (!menu) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node;
      if (menuRef.current?.contains(target) || menuPopRef.current?.contains(target)) return;
      menuViaKbdRef.current = false;
      setMenu(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        menuViaKbdRef.current = true;
        setMenu(false);
        window.requestAnimationFrame(() => menuTriggerRef.current?.focus({ preventScroll: true }));
      }
    };
    const onScrollOrResize = (event: Event) => {
      if (event.type === 'scroll' && menuPopRef.current?.contains(event.target as Node)) return;
      menuViaKbdRef.current = false;
      setMenu(false);
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('scroll', onScrollOrResize, true);
    window.addEventListener('resize', onScrollOrResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('scroll', onScrollOrResize, true);
      window.removeEventListener('resize', onScrollOrResize);
    };
  }, [menu]);

  useLayoutEffect(() => {
    if (!repoMenuPresence.mounted) return;
    const pop = menuPopRef.current;
    if (!pop) return;
    if (menu && typeof pop.showPopover === 'function') {
      try {
        if (!pop.matches(':popover-open')) pop.showPopover();
      } catch {
        /* 退化为普通 fixed 定位 */
      }
    }
    const myGen = ++menuGenRef.current;
    cancelAnimations(menuAnimsRef.current);
    if (menu) {
      const pos = syncRepoMenuLayout();
      menuAnimsRef.current = animatePopoverEnter(pop, {
        viaKeyboard: menuViaKbdRef.current,
        originX: pos?.alignRight ? 4 : -4,
        originY: pos?.placement === 'top' ? 5 : -5,
        itemSelector: 'button',
      });
    } else {
      const pos = repoMenuLayoutRef.current;
      const anims = animatePopoverExit(pop, {
        viaKeyboard: menuViaKbdRef.current,
        originX: pos?.alignRight ? 4 : -4,
        originY: pos?.placement === 'top' ? 5 : -5,
      });
      menuAnimsRef.current = anims;
      const cleanup = () => {
        if (menuGenRef.current !== myGen) return;
        if (typeof pop.hidePopover === 'function') {
          try {
            if (pop.matches(':popover-open')) pop.hidePopover();
          } catch {
            /* 忽略已关闭状态 */
          }
        }
        repoMenuPresence.finishExit();
      };
      if (anims.length === 0) cleanup();
      else void finishAnimations(anims).then(cleanup);
    }
    return () => {
      if (!menu) cancelAnimations(menuAnimsRef.current);
    };
  }, [menu, repoMenuPresence.mounted, repoMenuPresence.finishExit, syncRepoMenuLayout]);

  useLayoutEffect(() => {
    if (!repoCtxPresence.mounted) return;
    const pop = repoContextMenuRef.current;
    if (!pop) return;
    const myGen = ++repoCtxGenRef.current;
    cancelAnimations(repoCtxAnimsRef.current);
    if (repoContextMenu) {
      repoCtxAnimsRef.current = animatePopoverEnter(pop, {
        originX: 0,
        originY: -4,
        duration: 185,
      });
    } else {
      const anims = animatePopoverExit(pop, { originX: 0, originY: -4, duration: 150 });
      repoCtxAnimsRef.current = anims;
      if (anims.length === 0) {
        repoCtxPresence.finishExit();
      } else {
        void finishAnimations(anims).then(() => {
          if (repoCtxGenRef.current === myGen) repoCtxPresence.finishExit();
        });
      }
    }
  }, [repoContextMenu, repoCtxPresence.mounted, repoCtxPresence.finishExit]);

  useLayoutEffect(() => {
    if (!fileMenuPresence.mounted) return;
    const pop = fileMenuRef.current;
    if (!pop) return;
    const myGen = ++fileMenuGenRef.current;
    cancelAnimations(fileMenuAnimsRef.current);
    if (fileMenu) {
      fileMenuAnimsRef.current = animatePopoverEnter(pop, {
        originX: 0,
        originY: -4,
        duration: 185,
      });
    } else {
      const anims = animatePopoverExit(pop, { originX: 0, originY: -4, duration: 150 });
      fileMenuAnimsRef.current = anims;
      if (anims.length === 0) {
        fileMenuPresence.finishExit();
      } else {
        void finishAnimations(anims).then(() => {
          if (fileMenuGenRef.current === myGen) fileMenuPresence.finishExit();
        });
      }
    }
  }, [fileMenu, fileMenuPresence.mounted, fileMenuPresence.finishExit]);

  useEffect(() => {
    if (!repoContextMenu) return;
    const onPointerDown = (event: PointerEvent) => {
      if (!repoContextMenuRef.current?.contains(event.target as Node)) setRepoContextMenu(null);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setRepoContextMenu(null);
    };
    const onScroll = () => setRepoContextMenu(null);
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('scroll', onScroll, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('scroll', onScroll, true);
    };
  }, [repoContextMenu]);

  useEffect(() => {
    if (!fileMenu) return;
    const onPointerDown = (event: PointerEvent) => {
      if (!fileMenuRef.current?.contains(event.target as Node)) setFileMenu(null);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setFileMenu(null);
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [fileMenu]);

  const staged = status?.entries.filter(isStaged) ?? [];
  const changed = status?.entries.filter(isWorktreeChanged) ?? [];
  const untracked = status?.entries.filter(isUntracked) ?? [];
  const conflicts = status?.entries.filter((e) => e.conflict).length ?? 0;

  const normalizedQuery = query.trim().toLowerCase();
  const searching = normalizedQuery.length > 0;
  const visibleGroups = useMemo(
    () => buildChangeGroups(status?.entries, query, t),
    [status?.entries, query, t],
  );

  // 文件暂存跨组滑移（模式 h）+ 侧栏实时搜索过滤上移（模式 d）：
  // 所有坐标相对于 .repo-body 测绘，滚动祖先 .panel-scroll 不会产生虚假位移。
  useLayoutEffect(() => {
    const body = repoBodyRef.current;
    if (collapsed || !body) {
      flipPrevRef.current = { rows: new Map(), groups: new Map(), ready: false };
      return;
    }

    const groupEls = body.querySelectorAll<HTMLElement>('[data-flip-group]');
    const rowEls = body.querySelectorAll<HTMLElement>('[data-flip-row]');
    groupEls.forEach((el) => {
      if (typeof el.getAnimations === 'function') cancelAnimations(el.getAnimations());
    });
    rowEls.forEach((el) => {
      if (typeof el.getAnimations === 'function') cancelAnimations(el.getAnimations());
      el.classList.remove('flip-flying');
    });

    const bodyTop = body.getBoundingClientRect().top;
    const nextGroups = new Map<string, { el: HTMLElement; y: number }>();
    groupEls.forEach((el) => {
      const id = el.dataset.flipGroup;
      if (id) nextGroups.set(id, { el, y: el.getBoundingClientRect().top - bodyTop });
    });

    const nextRows = new Map<string, { el: HTMLElement; y: number; pathKey: string }>();
    rowEls.forEach((el) => {
      const key = el.dataset.flipRow;
      const pathKey = el.dataset.flipPath;
      if (key && pathKey && !el.closest('[hidden]')) {
        nextRows.set(key, { el, y: el.getBoundingClientRect().top - bodyTop, pathKey });
      }
    });

    const prev = flipPrevRef.current;
    if (prev.ready) {
      const reduced = prefersReducedMotion();
      const vanishedPathY = new Map<string, number>();
      for (const [prevKey, prevY] of prev.rows) {
        if (!nextRows.has(prevKey)) {
          const sep = prevKey.indexOf(':');
          if (sep > 0) vanishedPathY.set(prevKey.slice(sep + 1), prevY);
        }
      }

      if (!reduced) {
        for (const [gid, { el, y }] of nextGroups) {
          const prevY = prev.groups.get(gid);
          if (prevY === undefined) continue;
          const dy = prevY - y;
          if (Math.abs(dy) >= 0.5) {
            safeAnimate(
              el,
              [{ transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
              { duration: 270, easing: MOTION_EASE },
            );
          }
        }
      }

      for (const [rowKey, { el, y, pathKey }] of nextRows) {
        const prevY = prev.rows.get(rowKey);
        if (prevY !== undefined) {
          const dy = prevY - y;
          if (!reduced && Math.abs(dy) >= 0.5) {
            safeAnimate(
              el,
              [{ transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
              { duration: 270, easing: MOTION_EASE },
            );
          }
          continue;
        }
        const fromOtherGroupY = vanishedPathY.get(pathKey);
        if (fromOtherGroupY !== undefined) {
          if (reduced) {
            safeAnimate(el, [{ opacity: 0.25 }, { opacity: 1 }], {
              duration: REDUCED_FADE_MS,
              easing: 'ease',
            });
          } else {
            const dy = fromOtherGroupY - y;
            if (Math.abs(dy) >= 0.5) {
              el.classList.add('flip-flying');
              const anim = safeAnimate(
                el,
                [
                  { transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` },
                  { transform: 'translate3d(0, 0, 0)' },
                ],
                { duration: 270, easing: MOTION_EASE },
              );
              const clearFly = () => el.classList.remove('flip-flying');
              if (anim) {
                anim.onfinish = clearFly;
                anim.oncancel = clearFly;
              } else {
                clearFly();
              }
            }
          }
        } else {
          safeAnimate(
            el,
            reduced
              ? [{ opacity: 0 }, { opacity: 1 }]
              : [
                  { opacity: 0, transform: 'translate3d(0, 5px, 0)' },
                  { opacity: 1, transform: 'translate3d(0, 0, 0)' },
                ],
            { duration: reduced ? REDUCED_FADE_MS : 220, easing: MOTION_EASE },
          );
        }
      }
    }

    flipPrevRef.current = {
      rows: new Map([...nextRows].map(([k, v]) => [k, v.y])),
      groups: new Map([...nextGroups].map(([k, v]) => [k, v.y])),
      ready: true,
    };
  }, [collapsed, visibleGroups, collapsedGroups]);

  // 进入搜索时只展开「有命中」的分组，避免检索结果被折叠态吞掉；其余分组的折叠偏好保留，
  // 搜索期间用户再手动折叠视为明确意图，计数仍显示命中数，不再自动覆盖（参考 dsh-git-panel）。
  const searchStartedRef = useRef(false);
  useEffect(() => {
    const started = searching && !searchStartedRef.current;
    searchStartedRef.current = searching;
    if (!started) return;
    const matched = visibleGroups.map((group) => group.id);
    setCollapsedGroups((prev) => {
      if (!matched.some((id) => prev.has(id))) return prev;
      const next = new Set(prev);
      for (const id of matched) next.delete(id);
      return next;
    });
  }, [searching, visibleGroups]);

  // Shift 区间只按可见行取（折叠组跳过），剪枝则按全部行校验（折叠不算失效）。
  const orderedRowKeys = useMemo(
    () =>
      visibleGroups
        .filter((group) => !collapsedGroups.has(group.id))
        .flatMap((group) => group.matchedFiles.map((file) => `${group.id}:${file.pathKey}`)),
    [visibleGroups, collapsedGroups],
  );
  const allRowKeys = useMemo(
    () => visibleGroups.flatMap((group) => group.matchedFiles.map((file) => `${group.id}:${file.pathKey}`)),
    [visibleGroups],
  );

  function toggleGroup(groupId: 'index' | 'worktree' | 'untracked') {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }

  const activeRowKey =
    preview?.kind === 'change' && preview.repoId === repository.id
      ? `${preview.group}:${preview.pathKey}`
      : null;

  // 预览中的变更文件被暂存、取消暂存或 Reset 移组/消失后，自动关闭 Diff 抽屉，避免展示过期内容（参考 dsh-git-panel）。
  useEffect(() => {
    if (!status || !preview || preview.kind !== 'change' || preview.repoId !== repository.id) return;
    const list =
      preview.group === 'index'
        ? status.entries.filter(isStaged)
        : preview.group === 'worktree'
          ? status.entries.filter(isWorktreeChanged)
          : status.entries.filter(isUntracked);
    if (!list.some((entry) => entry.pathKey === preview.pathKey)) closePreview();
  }, [status, preview, repository.id, closePreview]);

  useEffect(() => {
    const valid = new Set(allRowKeys);
    setSelection((prev) => {
      if (prev.keys.size === 0) return prev;
      const next = new Set([...prev.keys].filter((k) => valid.has(k)));
      return next.size === prev.keys.size ? prev : { ...prev, keys: next };
    });
  }, [allRowKeys]);

  function selectRowWithModifiers(
    rowKey: string,
    isConflict: boolean,
    modifiers: { shift: boolean; toggle: boolean },
  ) {
    // 按住 Shift / Ctrl / Cmd 选择文件时立即收起已有 Diff 抽屉，避免多选与 Diff 面板互相干扰。
    if (preview) closePreview();
    if (isConflict) {
      setSelection({ keys: new Set(), anchor: null });
      return;
    }
    setSelection((prev) => {
      const baseAnchor = resolveShiftAnchor(orderedRowKeys, prev.anchor, activeRowKey);
      const res = applyMultiSelect(orderedRowKeys, prev.keys, baseAnchor, rowKey, modifiers);
      return { keys: res.selected, anchor: res.anchor };
    });
  }

  const selectedStaged = useMemo(
    () => staged.filter((file) => selectedKeys.has(`index:${file.pathKey}`)),
    [staged, selectedKeys],
  );
  const selectedUnstaged = useMemo(() => {
    const map = new Map<string, ChangeEntry>();
    for (const file of changed) {
      if (selectedKeys.has(`worktree:${file.pathKey}`)) map.set(file.pathKey, file);
    }
    for (const file of untracked) {
      if (selectedKeys.has(`untracked:${file.pathKey}`)) map.set(file.pathKey, file);
    }
    return [...map.values()];
  }, [changed, untracked, selectedKeys]);

  function clearMultiSelection() {
    setSelection((prev) => (prev.keys.size === 0 ? prev : { ...prev, keys: new Set() }));
  }

  async function stage(entries: ChangeEntry[], unstage: boolean, clearAfter = false) {
    const store = useApp.getState();
    const deduped = [...new Map(entries.map((e) => [e.pathKey, e])).values()];
    if (!status || store.busy[repository.id] || store.closing || !deduped.length) return;
    onSelectRepo(repository.id);
    store.setBusy(repository.id, true);
    try {
      const params = {
        repoId: repository.id,
        operationId: crypto.randomUUID(),
        // 重命名只有在“尚未落到另一侧”时才需要把旧路径一并传进去：
        // 暂存看工作区侧，取消暂存看 index 侧，避免给 git 一个不存在的 pathspec。
        files: deduped.map((e) => ({
          pathKey: e.pathKey,
          oldPathKey: (unstage ? e.indexStatus === 'R' : e.worktreeStatus === 'R')
            ? (e.oldPathKey ?? undefined)
            : undefined,
        })),
      };
      const result = await call(
        unstage ? window.collate.git.unstage(params) : window.collate.git.stage(params),
      );
      if (result.state !== 'completed')
        store.setError(result.error ?? new Error(i18n.t('workbench:changes.stageIncomplete')));
      else {
        if (clearAfter) clearMultiSelection();
        onStagingChanged();
      }
    } catch (e) {
      store.setError(e);
    } finally {
      store.setBusy(repository.id, false);
    }
    void store.refresh(repository.id).catch(store.setError);
  }

  async function sync(kind: 'fetch' | 'pull' | 'push', strategy?: 'ff-only' | 'merge' | 'rebase') {
    const store = useApp.getState();
    setMenu(false);
    store.setBusy(repository.id, true);
    try {
      const p = { repoId: repository.id, operationId: crypto.randomUUID() };
      const result = await call(
        kind === 'pull'
          ? window.collate.git.pull({ ...p, strategy })
          : kind === 'push'
            ? window.collate.git.push(p)
            : window.collate.git.fetch(p),
      );
      useApp.setState((s) => ({ operations: { ...s.operations, [repository.id]: result } }));
      await store.refresh(repository.id);
      if (kind === 'pull' && result.error?.code === 'PULL_STRATEGY_REQUIRED') {
        setPullChoice(true);
      } else if (kind === 'push' && result.error) {
        const latest = useApp.getState().statuses[repository.id] ?? status;
        onPushFailed(
          buildPushFailContext({
            repoId: repository.id,
            repoName: repository.displayName,
            branchName: latest?.branchName,
            branchRef: latest?.expected.branchRef ?? null,
            operation: result,
            headOid: latest?.expected.headOid,
            fromCommit: false,
            aheadCount: latest?.upstream?.ahead,
          }),
        );
      } else if (result.error) {
        store.notify('error', formatAppError(result.error, i18n.t), {
          id: `op:${result.id}`,
          title: i18n.t('workbench:changes.opFailedTitle', {
            name: repository.displayName,
            state: opStateLabel(result.state, 'workbench:opStates.failed'),
          }),
        });
      } else {
        if (kind === 'push') onPushSucceeded(repository.id);
        store.notify(
          'success',
          i18n.t(
            kind === 'fetch'
              ? 'workbench:changes.fetchedToast'
              : kind === 'pull'
                ? 'workbench:changes.pulledToast'
                : 'workbench:changes.pushedToast',
          ),
        );
      }
    } catch (e) {
      store.setError(e);
    } finally {
      store.setBusy(repository.id, false);
    }
  }

  return (
    <section className="repo-sec repository-card">
      <header
        className={`repo-head ${inReviewScope ? 'in-review' : ''}`}
        onClick={() => {
          onSelectRepo(repository.id);
          setCollapsed((value) => !value);
        }}
        onContextMenu={(event) => {
          event.preventDefault();
          onSelectRepo(repository.id);
          closePreview();
          setMenu(false);
          setFileMenu(null);
          setRepoContextMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        <span className="repo-chev">
          <ChevronRight size={13} className={`chev-rot ${!collapsed ? 'open' : ''}`} />
        </span>
        <span className="repo-name" title={fullPath(repository.rootDisplayPath, platform)}>
          {repository.displayName}
        </span>
        {status?.branchName ? (
          <span className="repo-branch" title={status.branchName}>
            <GitBranch size={11} />
            <span>{status.branchName}</span>
          </span>
        ) : statusError ? (
          <span className="repo-branch repo-branch-error" title={statusError}>
            <span>{t('workbench:changes.unavailable')}</span>
          </span>
        ) : (
          <span className="repo-branch repo-branch-loading">
            <span>{t('workbench:changes.loading')}</span>
          </span>
        )}
        {status?.upstream && (status.upstream.behind > 0 || status.upstream.ahead > 0) && (
          <span
            className="repo-count"
            title={t('workbench:changes.upstreamTooltip', {
              behind: status.upstream.behind,
              ahead: status.upstream.ahead,
            })}
          >
            {status.upstream.behind > 0 && (
              <>
                <ArrowDown size={10} />
                {status.upstream.behind}
              </>
            )}
            {status.upstream.ahead > 0 && (
              <>
                <ArrowUp size={10} />
                {status.upstream.ahead}
              </>
            )}
          </span>
        )}
        {conflicts > 0 && (
          <span
            className="repo-count repo-count-conflict"
            title={t('common:counts.conflicts', { count: conflicts })}
          >
            <AlertTriangle size={11} />
            {conflicts}
          </span>
        )}
        <span className="spacer" />
        <div className="repo-head-acts">
          <button
            className="icon-btn sm"
            title={t('workbench:changes.pullTitle')}
            aria-label={t('workbench:changes.pullAria', { name: repository.displayName })}
            disabled={busy || closing}
            onClick={(event) => {
              event.stopPropagation();
              void sync('pull');
            }}
          >
            {busy ? <span className="mini-spinner" /> : <ArrowDownToLine size={13} />}
          </button>
          <div className="repo-menu-wrap" ref={menuRef}>
            <button
              ref={menuTriggerRef}
              className="icon-btn sm"
              title={t('workbench:changes.moreActions')}
              aria-label={t('workbench:changes.moreActionsAria', { name: repository.displayName })}
              aria-expanded={menu}
              onClick={(event) => {
                event.stopPropagation();
                menuViaKbdRef.current = event.detail === 0;
                if (!menu) syncRepoMenuLayout();
                setMenu((value) => !value);
              }}
            >
              <MoreHorizontal size={13} />
            </button>
            {repoMenuPresence.mounted &&
              createPortal(
                <div
                  ref={menuPopRef}
                  popover="manual"
                  className="repo-menu is-portaled has-hover-pill js-motion"
                  inert={!menu}
                  style={
                    repoMenuLayout
                      ? {
                          left: repoMenuLayout.left,
                          ...(repoMenuLayout.top !== undefined ? { top: repoMenuLayout.top } : {}),
                          ...(repoMenuLayout.bottom !== undefined ? { bottom: repoMenuLayout.bottom } : {}),
                          minWidth: repoMenuLayout.minWidth,
                          maxWidth: repoMenuLayout.maxWidth,
                          transformOrigin: repoMenuLayout.transformOrigin,
                        }
                      : undefined
                  }
                  onClick={(event) => event.stopPropagation()}
                  onMouseOver={(event) => {
                    const btn = (event.target as Element).closest<HTMLButtonElement>('button:not(:disabled)');
                    const pill = menuHoverPillRef.current;
                    if (!btn || !pill || !menuPopRef.current?.contains(btn)) return;
                    pill.style.opacity = '1';
                    pill.style.height = `${btn.offsetHeight}px`;
                    pill.style.transform = `translate3d(0, ${btn.offsetTop}px, 0)`;
                    pill.classList.toggle('danger', btn.classList.contains('danger'));
                  }}
                  onMouseLeave={() => {
                    if (menuHoverPillRef.current) menuHoverPillRef.current.style.opacity = '0';
                  }}
                >
                  <span ref={menuHoverPillRef} className="menu-hover-pill" aria-hidden="true" />
                  <button
                    onClick={() => {
                      setMenu(false);
                      if (inReviewScope) onRemoveRepoReview(repository.id);
                      else onAddRepoReview(repository);
                    }}
                  >
                    {inReviewScope
                      ? t('workbench:changes.removeFromReviewScope')
                      : t('workbench:changes.addToReviewScope')}
                  </button>
                  <div className="repo-menu-sep" />
                  <button disabled={busy || closing} onClick={() => void sync('fetch')}>
                    {t('workbench:changes.fetchAction')}
                  </button>
                  <button disabled={busy || closing} onClick={() => void sync('push')}>
                    {t('workbench:changes.pushAction')}
                  </button>
                  <button
                    onClick={() => {
                      setMenu(false);
                      const store = useApp.getState();
                      void store.refresh(repository.id).catch(store.setError);
                    }}
                  >
                    {t('workbench:changes.refreshStatus')}
                  </button>
                  <div className="repo-menu-sep" />
                  <button
                    disabled={!status?.expected.headOid || busy || closing}
                    onClick={() => {
                      setMenu(false);
                      if (!status?.expected.headOid) return;
                      onRequestReset(repository, 'soft');
                    }}
                  >
                    {t('workbench:changes.resetSoftAction')}
                  </button>
                  <button
                    className="danger"
                    disabled={!status?.expected.headOid || busy || closing}
                    onClick={() => {
                      setMenu(false);
                      if (!status?.expected.headOid) return;
                      onRequestReset(repository, 'hard');
                    }}
                  >
                    {t('workbench:changes.resetHardAction')}
                  </button>
                </div>,
                document.body,
              )}
          </div>
        </div>
      </header>

      {!collapsed && (
        <div
          ref={repoBodyRef}
          className="repo-body"
          onKeyDown={(e) => {
            if (e.key === 'Escape' && selectedKeys.size > 0) {
              e.stopPropagation();
              clearMultiSelection();
            }
          }}
        >
          {pullChoice && (
            <div className="pull-choice">
              <p>{t('workbench:changes.pullDivergedPrompt')}</p>
              <div className="pull-choice-acts">
                {(['merge', 'rebase', 'ff-only'] as const).map((strategy) => (
                  <button
                    className="btn small"
                    key={strategy}
                    onClick={() => {
                      setPullChoice(false);
                      void sync('pull', strategy);
                    }}
                  >
                    {strategy}
                  </button>
                ))}
                <button className="btn small ghost" onClick={() => setPullChoice(false)}>
                  {t('common:actions.cancel')}
                </button>
              </div>
            </div>
          )}
          {visibleGroups.map((group) => {
            const stagedGroup = group.id === 'index';
            const files = group.matchedFiles;
            const expanded = !collapsedGroups.has(group.id);
            const groupDomId = `change-group-${repository.id}-${group.id}`;
            return (
              <div
                className={`change-group ${group.id}${files.length === 0 ? ' is-empty' : ''}${expanded ? '' : ' is-collapsed'}`}
                key={group.id}
                data-flip-group={group.id}
              >
                <header className="group-head">
                  <button
                    type="button"
                    className="group-toggle"
                    aria-expanded={expanded}
                    aria-controls={groupDomId}
                    title={
                      expanded
                        ? t('workbench:changes.collapseGroup', { group: group.label })
                        : t('workbench:changes.expandGroup', { group: group.label })
                    }
                    onClick={() => toggleGroup(group.id)}
                  >
                    <ChevronRight size={13} className={`chev-rot ${expanded ? 'open' : ''}`} />
                    <span className="group-label">{group.label}</span>
                    <span className="group-count">{files.length}</span>
                  </button>
                  {files.length > 0 && (
                    <button
                      className="icon-btn xs"
                      title={
                        stagedGroup
                          ? t('workbench:changes.unstageGroupTitle')
                          : t('workbench:changes.stageGroupTitle')
                      }
                      aria-label={t(
                        stagedGroup ? 'workbench:changes.unstageAllAria' : 'workbench:changes.stageAllAria',
                        { name: repository.displayName },
                      )}
                      disabled={busy || closing}
                      onClick={() => void stage(files, stagedGroup, true)}
                    >
                      {stagedGroup ? <Minus size={12} /> : <Plus size={12} />}
                    </button>
                  )}
                </header>
                <div className="group-files" id={groupDomId} hidden={!expanded}>
                  {files.map((file) => {
                    const glyph = glyphOf(file, stagedGroup);
                    const { base, dir } = splitDisplayPath(file.displayPath);
                    const partial = isPartiallyStaged(file);
                    const rowKey = `${group.id}:${file.pathKey}`;
                    const isMulti = selectedKeys.has(rowKey);
                    const selected =
                      preview?.kind === 'change' &&
                      preview.repoId === repository.id &&
                      preview.pathKey === file.pathKey &&
                      preview.group === group.id;
                    const batchTargets = isMulti ? (stagedGroup ? selectedStaged : selectedUnstaged) : [file];
                    const useBatch = isMulti && batchTargets.length > 1;
                    return (
                      <div
                        className={`change-file ${selected ? 'selected' : ''} ${isMulti ? 'multi-selected' : ''}`}
                        key={rowKey}
                        data-flip-row={rowKey}
                        data-flip-path={file.pathKey}
                        onMouseDown={(event) => {
                          if (event.button === 0 && shouldSuppressPreviewOnClick(event)) {
                            // 阻止 Shift 框选带出蓝色文本选区与焦点抢占（参考 dsh-git-panel）。
                            event.preventDefault();
                            // macOS 上 Ctrl + 左键会触发 contextmenu 而跳过 click，直接在此完成多选。
                            if (platform === 'darwin' && event.ctrlKey && !event.metaKey) {
                              ctrlMouseDownRef.current = rowKey;
                              onSelectRepo(repository.id);
                              selectRowWithModifiers(rowKey, file.conflict, {
                                shift: event.shiftKey,
                                toggle: true,
                              });
                            }
                          }
                        }}
                        onContextMenu={(e) => {
                          e.preventDefault();
                          if (platform === 'darwin' && ctrlMouseDownRef.current === rowKey) {
                            ctrlMouseDownRef.current = null;
                            return;
                          }
                          onSelectRepo(repository.id);
                          setSelection((prev) =>
                            !prev.keys.has(rowKey) && prev.keys.size > 0
                              ? { keys: new Set([rowKey]), anchor: rowKey }
                              : prev,
                          );
                          setFileMenu({ x: e.clientX, y: e.clientY, group: group.id, entry: file });
                        }}
                      >
                        <button
                          className="file-open"
                          data-preview-trigger
                          aria-label={t(
                            stagedGroup
                              ? 'workbench:changes.viewDiffAriaStaged'
                              : 'workbench:changes.viewDiffAriaWorktree',
                            { path: file.displayPath },
                          )}
                          title={file.displayPath}
                          onClick={(event) => {
                            if (ctrlMouseDownRef.current === rowKey) {
                              ctrlMouseDownRef.current = null;
                              return;
                            }
                            onSelectRepo(repository.id);
                            const shift = event.shiftKey;
                            const toggle = event.metaKey || event.ctrlKey;
                            if (shift || toggle) {
                              event.preventDefault();
                              selectRowWithModifiers(rowKey, file.conflict, { shift, toggle });
                              return;
                            }
                            setSelection({ keys: new Set(), anchor: rowKey });
                            open({
                              kind: 'change',
                              repoId: repository.id,
                              pathKey: file.pathKey,
                              oldPathKey: file.oldPathKey ?? undefined,
                              group: group.id,
                              title: file.displayPath,
                              position: 'drawer',
                              origin: 'left',
                            });
                          }}
                        >
                          <span className={`file-dot ${glyph.kind}`} aria-hidden="true" />
                          <span className={`file-name ${glyph.letter === 'D' ? 'is-deleted' : ''}`}>
                            {base}
                          </span>
                          {dir && (
                            <span className="file-dir">
                              <bdi dir="ltr">{dir}</bdi>
                            </span>
                          )}
                        </button>
                        {partial && (
                          <span className="file-partial" title={t('workbench:changes.partialTooltip')}>
                            {t('workbench:changes.partialBadge')}
                          </span>
                        )}
                        <span className="row-actions">
                          <button
                            className="icon-btn xs"
                            title={
                              useBatch
                                ? stagedGroup
                                  ? t('workbench:changes.unstageSelected', { count: batchTargets.length })
                                  : t('workbench:changes.stageSelected', { count: batchTargets.length })
                                : stagedGroup
                                  ? t('workbench:changes.unstageFile')
                                  : t('workbench:changes.stageFile')
                            }
                            aria-label={t(
                              stagedGroup
                                ? 'workbench:changes.unstageFileAria'
                                : 'workbench:changes.stageFileAria',
                              { path: file.displayPath },
                            )}
                            disabled={busy || closing}
                            onMouseDown={(event) => event.stopPropagation()}
                            onClick={(event) => {
                              event.stopPropagation();
                              void stage(batchTargets, stagedGroup, useBatch);
                            }}
                          >
                            {stagedGroup ? <Minus size={12} /> : <Plus size={12} />}
                          </button>
                        </span>
                        <span className={`file-badge ${glyph.kind}`}>{glyph.letter}</span>
                      </div>
                    );
                  })}
                </div>
              </div>
            );
          })}
          {status && normalizedQuery && visibleGroups.length === 0 && (
            <div className="group-empty">{t('workbench:changes.noMatchingFiles')}</div>
          )}
        </div>
      )}
      {fileMenuPresence.mounted &&
        lastFileMenu &&
        (() => {
          const activeFileMenu = fileMenu ?? lastFileMenu;
          const pos = positionContextMenu(activeFileMenu.x, activeFileMenu.y, 202, 162);
          return createPortal(
            <div
              ref={fileMenuRef}
              className="context-menu js-motion"
              role="menu"
              inert={!fileMenu}
              style={
                {
                  left: pos.left,
                  top: pos.top,
                  transformOrigin: pos.origin,
                  '--xpop-y': pos.flippedY ? '3px' : '-3px',
                } as React.CSSProperties
              }
              onClick={(e) => e.stopPropagation()}
            >
              {(() => {
                const stagedSide = activeFileMenu.group === 'index';
                const rowKey = `${activeFileMenu.group}:${activeFileMenu.entry.pathKey}`;
                const isMulti = selectedKeys.has(rowKey);
                const targets = isMulti
                  ? stagedSide
                    ? selectedStaged
                    : selectedUnstaged
                  : [activeFileMenu.entry];
                return (
                  <>
                    <button
                      role="menuitem"
                      disabled={busy || closing}
                      onClick={() => {
                        setFileMenu(null);
                        void stage(targets, stagedSide, isMulti);
                      }}
                    >
                      {stagedSide ? <Minus size={13} /> : <Plus size={13} />}
                      {targets.length > 1
                        ? stagedSide
                          ? t('workbench:changes.unstageSelected', { count: targets.length })
                          : t('workbench:changes.stageSelected', { count: targets.length })
                        : stagedSide
                          ? t('workbench:changes.unstageFile')
                          : t('workbench:changes.stageFile')}
                    </button>
                    <button
                      role="menuitem"
                      onClick={() => {
                        const { entry, group } = activeFileMenu;
                        setFileMenu(null);
                        open({
                          kind: 'change',
                          repoId: repository.id,
                          pathKey: entry.pathKey,
                          oldPathKey: entry.oldPathKey ?? undefined,
                          group,
                          title: entry.displayPath,
                          position: 'drawer',
                          origin: 'left',
                        });
                      }}
                    >
                      <Eye size={13} />
                      {t('workbench:changes.viewDiff')}
                    </button>
                    <div className="context-menu-sep" />
                    <button
                      role="menuitem"
                      onClick={() => {
                        const text = activeFileMenu.entry.displayPath;
                        setFileMenu(null);
                        const store = useApp.getState();
                        void call(window.collate.app.copy({ text }))
                          .then(() => store.notify('success', t('workbench:changes.copiedFilePath')))
                          .catch(store.setError);
                      }}
                    >
                      <Copy size={13} />
                      {t('workbench:changes.copyFilePath')}
                    </button>
                    {selectedKeys.size > 0 && (
                      <button
                        role="menuitem"
                        onClick={() => {
                          setFileMenu(null);
                          clearMultiSelection();
                        }}
                      >
                        <X size={13} />
                        {t('workbench:changes.cancelMultiSelect')}
                      </button>
                    )}
                  </>
                );
              })()}
            </div>,
            document.body,
          );
        })()}
      {repoCtxPresence.mounted &&
        lastRepoCtx &&
        (() => {
          const activeRepoCtx = repoContextMenu ?? lastRepoCtx;
          const pos = positionContextMenu(activeRepoCtx.x, activeRepoCtx.y, 208, 176);
          return createPortal(
            <div
              ref={repoContextMenuRef}
              className="context-menu js-motion"
              role="menu"
              inert={!repoContextMenu}
              style={
                {
                  left: pos.left,
                  top: pos.top,
                  transformOrigin: pos.origin,
                  '--xpop-y': pos.flippedY ? '3px' : '-3px',
                } as React.CSSProperties
              }
              onClick={(e) => e.stopPropagation()}
            >
              <button
                role="menuitem"
                onClick={() => {
                  setRepoContextMenu(null);
                  if (inReviewScope) onRemoveRepoReview(repository.id);
                  else onAddRepoReview(repository);
                }}
              >
                {inReviewScope ? <X size={13} /> : <Plus size={13} />}
                {inReviewScope
                  ? t('workbench:changes.removeFromReviewScope')
                  : t('workbench:changes.addToReviewScope')}
              </button>
              <div className="context-menu-sep" />
              <button
                role="menuitem"
                disabled={busy || closing}
                onClick={() => {
                  setRepoContextMenu(null);
                  void sync('fetch');
                }}
              >
                <RefreshCw size={13} />
                {t('workbench:changes.fetchAction')}
              </button>
              <button
                role="menuitem"
                disabled={busy || closing}
                onClick={() => {
                  setRepoContextMenu(null);
                  void sync('push');
                }}
              >
                <Upload size={13} />
                {t('workbench:changes.pushAction')}
              </button>
              <button
                role="menuitem"
                onClick={() => {
                  setRepoContextMenu(null);
                  const store = useApp.getState();
                  void store.refresh(repository.id).catch(store.setError);
                }}
              >
                <RefreshCw size={13} />
                {t('workbench:changes.refreshStatus')}
              </button>
            </div>,
            document.body,
          );
        })()}
    </section>
  );
}

function CommitComposer({
  repositories,
  activeRepoId,
  onSelectRepo,
  submit,
  editRule,
  platform,
  panelRef,
  panelScrollRef,
  composerHeight,
  onComposerHeightChange,
}: {
  repositories: Repository[];
  activeRepoId: string;
  onSelectRepo: (repoId: string) => void;
  submit: (repos: Repository[], push: boolean) => Promise<void>;
  editRule: (repo: Repository) => void;
  platform: string;
  panelRef: RefObject<HTMLDivElement | null>;
  panelScrollRef: RefObject<HTMLDivElement | null>;
  composerHeight: number;
  onComposerHeightChange: (height: number) => void;
}) {
  const { t } = useTranslation('workbench');
  const statuses = useApp((s) => s.statuses);
  const drafts = useApp((s) => s.drafts);
  const busyMap = useApp((s) => s.busy);
  const profileId = useApp((s) => s.profileId);
  const closing = useApp((s) => s.closing);

  const activeRepo = repositories.find((r) => r.id === activeRepoId) ?? repositories[0];
  const repoIdsKey = repositories.map((r) => `${r.id}:${r.displayName}`).join('|');
  const activeDraft = activeRepo ? (drafts[activeRepo.id] ?? { text: '', version: 0, edit: 0 }) : null;
  const generating = Boolean(activeDraft?.generating);
  const cancelling = Boolean(activeDraft?.cancelling);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const sashRef = useRef<HTMLDivElement | null>(null);
  const composerTabsRef = useRef<HTMLDivElement>(null);
  const composerIndRef = useRef<HTMLSpanElement>(null);
  const prevComposerTabRef = useRef<HTMLButtonElement | null>(null);
  const preferredHeightRef = useRef(composerHeight);
  preferredHeightRef.current = composerHeight;
  const draggingRef = useRef(false);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const readyRepos = repositories.filter((repo) => {
    const st = statuses[repo.id];
    const d = drafts[repo.id];
    return Boolean(
      st &&
      !st.indexConflict &&
      st.entries.some(isStaged) &&
      d?.text.trim() &&
      !d.generating &&
      !busyMap[repo.id] &&
      !closing,
    );
  });
  const hasBatchBar = readyRepos.length >= 2;

  const syncEffectiveHeight = useCallback(
    (desired: number) => {
      const textareaEl = textareaRef.current;
      if (!textareaEl) return;
      const panelEl = panelRef.current;
      const scrollEl = panelScrollRef.current;
      if (!panelEl || !scrollEl || panelEl.getBoundingClientRect().height <= 0) {
        const fallback = Math.max(COMPOSER_MIN_HEIGHT, Math.round(desired));
        textareaEl.style.height = `${fallback}px`;
        sashRef.current?.setAttribute('aria-valuemin', String(COMPOSER_MIN_HEIGHT));
        sashRef.current?.setAttribute('aria-valuenow', String(fallback));
        return;
      }
      const maxH = resolveComposerMaxHeight({
        scrollHeight: scrollEl.getBoundingClientRect().height,
        textareaHeight: textareaEl.getBoundingClientRect().height,
      });
      const { heightPx } = clampComposerHeight({ desiredPx: desired, maxPx: maxH });
      textareaEl.style.height = `${heightPx}px`;
      if (sashRef.current) {
        sashRef.current.setAttribute('aria-valuemin', String(COMPOSER_MIN_HEIGHT));
        sashRef.current.setAttribute('aria-valuemax', String(maxH));
        sashRef.current.setAttribute('aria-valuenow', String(heightPx));
      }
    },
    [panelRef, panelScrollRef],
  );

  useLayoutEffect(() => {
    if (draggingRef.current) return;
    syncEffectiveHeight(composerHeight);
  }, [composerHeight, hasBatchBar, repoIdsKey, syncEffectiveHeight]);

  useEffect(() => {
    const panelEl = panelRef.current;
    if (!panelEl || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (draggingRef.current) return;
      syncEffectiveHeight(preferredHeightRef.current);
    });
    ro.observe(panelEl);
    return () => ro.disconnect();
  }, [panelRef, syncEffectiveHeight]);

  useEffect(() => () => dragCleanupRef.current?.(), []);

  useLayoutEffect(() => {
    const bar = composerTabsRef.current;
    const ind = composerIndRef.current;
    if (!bar || !ind) return;
    const activeBtn = bar.querySelector<HTMLButtonElement>(':scope > button.repo-tab.active');
    const prevBtn = prevComposerTabRef.current;
    const switched = Boolean(prevBtn && prevBtn.isConnected && activeBtn && prevBtn !== activeBtn);
    applyFloatingIndicator(ind, prevBtn, activeBtn, {
      animate: switched,
      viaKeyboard: isKeyboardModality(),
    });
    if (activeBtn) {
      scrollChildIntoViewX(bar, activeBtn, { smooth: switched });
    }
    prevComposerTabRef.current = activeBtn;
  }, [activeRepo?.id, repoIdsKey]);

  useEffect(() => {
    const bar = composerTabsRef.current;
    const ind = composerIndRef.current;
    if (!bar || !ind || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      const activeBtn = bar.querySelector<HTMLButtonElement>(':scope > button.repo-tab.active');
      applyFloatingIndicator(ind, null, activeBtn, { animate: false });
    });
    ro.observe(bar);
    for (const child of bar.children) {
      if (child !== ind) ro.observe(child);
    }
    return () => ro.disconnect();
  }, [repoIdsKey]);

  useEffect(() => {
    if (!generating) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, [generating, activeRepo?.id]);

  useEffect(() => {
    if (!generating || activeDraft?.genPhase !== 'streaming') return;
    const el = textareaRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [generating, activeDraft?.genPhase, activeDraft?.text]);

  if (!activeRepo || !activeDraft) return null;

  const draft = activeDraft;
  const status = statuses[activeRepo.id];
  const staged = status?.entries.filter(isStaged).length ?? 0;
  const repoBusy = Boolean(busyMap[activeRepo.id]);
  const canCommit = Boolean(
    staged && draft.text.trim() && !generating && !repoBusy && !closing && !status?.indexConflict,
  );
  const elapsedSeconds =
    generating && draft.genStartedAt ? Math.max(0, Math.floor((nowMs - draft.genStartedAt) / 1000)) : 0;

  function startComposerResize(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || draggingRef.current) return;
    const textareaEl = textareaRef.current;
    const scrollEl = panelScrollRef.current;
    if (!textareaEl || !scrollEl) return;
    event.preventDefault();
    const handle = event.currentTarget;
    const activePointerId = event.pointerId;
    const startY = event.clientY;
    const startHeight = textareaEl.getBoundingClientRect().height;
    const maxH = resolveComposerMaxHeight({
      scrollHeight: scrollEl.getBoundingClientRect().height,
      textareaHeight: startHeight,
    });
    let current = Math.round(startHeight);
    let moved = false;
    let finished = false;
    draggingRef.current = true;
    const dragLock = beginResizeDrag('row');
    handle.classList.add('dragging');
    const onMove = (moveEvent: PointerEvent) => {
      if (moveEvent.pointerId !== activePointerId) return;
      moveEvent.preventDefault();
      const raw = startHeight + (startY - moveEvent.clientY);
      const clamped = clampComposerHeight({ desiredPx: raw, maxPx: maxH });
      if (Math.abs(moveEvent.clientY - startY) >= 1) moved = true;
      current = clamped.heightPx;
      dragLock.setCursor(clamped.boundary === 'min' ? 'row-n' : clamped.boundary === 'max' ? 'row-s' : 'row');
      textareaEl.style.height = `${current}px`;
      handle.setAttribute('aria-valuemin', String(COMPOSER_MIN_HEIGHT));
      handle.setAttribute('aria-valuemax', String(maxH));
      handle.setAttribute('aria-valuenow', String(current));
    };
    const finish = (commit: boolean) => {
      if (finished) return;
      finished = true;
      draggingRef.current = false;
      dragCleanupRef.current = null;
      dragLock.end();
      handle.classList.remove('dragging');
      document.removeEventListener('pointermove', onMove);
      document.removeEventListener('pointerup', onPointerEnd);
      document.removeEventListener('pointercancel', onPointerEnd);
      handle.removeEventListener('lostpointercapture', onPointerEnd);
      if (typeof handle.hasPointerCapture === 'function' && handle.hasPointerCapture(activePointerId)) {
        try {
          handle.releasePointerCapture(activePointerId);
        } catch {
          /* 忽略已失效指针的释放异常 */
        }
      }
      if (commit) {
        const changed = moved && current !== Math.round(startHeight);
        if (changed) onComposerHeightChange(current);
        syncEffectiveHeight(changed ? current : preferredHeightRef.current);
      }
    };
    const onPointerEnd = (endEvent: PointerEvent) => {
      if (endEvent.pointerId !== activePointerId) return;
      finish(true);
    };
    dragCleanupRef.current = () => finish(false);
    document.addEventListener('pointermove', onMove);
    document.addEventListener('pointerup', onPointerEnd);
    document.addEventListener('pointercancel', onPointerEnd);
    handle.addEventListener('lostpointercapture', onPointerEnd);
    if (typeof handle.setPointerCapture === 'function') {
      try {
        handle.setPointerCapture(activePointerId);
      } catch {
        finish(false);
      }
    }
  }

  function cancelGenerate(repoId: string) {
    const current = useApp.getState().drafts[repoId];
    if (!current?.generating || current.cancelling || !current.genRequestId) return;
    const requestId = current.genRequestId;
    useApp.setState((s) => {
      const existing = s.drafts[repoId];
      if (!existing?.generating || existing.genRequestId !== requestId) return s;
      return {
        drafts: {
          ...s.drafts,
          [repoId]: { ...existing, cancelling: true },
        },
      };
    });
    void call(window.collate.messages.cancel({ requestId })).catch((e) => {
      useApp.setState((s) => {
        const existing = s.drafts[repoId];
        if (!existing?.generating || existing.genRequestId !== requestId || !existing.cancelling) return s;
        return {
          drafts: {
            ...s.drafts,
            [repoId]: { ...existing, cancelling: false },
          },
        };
      });
      useApp.getState().setError(e);
    });
  }

  async function generate(repoId: string) {
    const store = useApp.getState();
    if (store.drafts[repoId]?.generating) return;
    const originalText = store.drafts[repoId]?.text ?? '';
    const requestId = crypto.randomUUID();
    const startedAt = Date.now();
    useApp.setState((s) => {
      const existing = s.drafts[repoId] ?? { text: originalText, version: 0, edit: 0 };
      return {
        drafts: {
          ...s.drafts,
          [repoId]: {
            ...existing,
            generating: true,
            cancelling: false,
            genRequestId: requestId,
            genPhase: 'preparing',
            genStartedAt: startedAt,
            previousText: originalText,
            candidate: undefined,
          },
        },
      };
    });
    try {
      const saved = await useApp.getState().saveDraft(repoId);
      const afterSave = useApp.getState().drafts[repoId];
      if (!afterSave?.generating || afterSave.genRequestId !== requestId || afterSave.cancelling) {
        useApp.getState().applyMessageStream({ requestId, repoId, phase: 'cancelled', text: '' });
        await useApp.getState().persist();
        useApp.getState().notify('info', i18n.t('workbench:composer.stoppedToast'));
        return;
      }
      const current = useApp.getState();
      const result = await call(
        window.collate.messages.generate({
          workspaceId: current.activeId,
          repoId,
          profileId: current.profileId,
          ...(current.selectedModel ? { model: current.selectedModel } : {}),
          expectedEditVersion: saved.editVersion,
          requestId,
        }),
      );
      useApp.getState().applyMessageStream({
        requestId,
        repoId,
        phase: 'done',
        text: result.candidate,
      });
      await useApp.getState().persist();
      useApp.getState().notify('success', i18n.t('workbench:composer.generatedToast'));
    } catch (e) {
      const code = (e as { code?: string } | null)?.code;
      if (code === 'CANCELLED') {
        const latest = useApp.getState().drafts[repoId];
        if (latest?.generating && latest.genRequestId === requestId) {
          const partial = latest.genPhase === 'streaming' ? latest.text : '';
          useApp.getState().applyMessageStream({ requestId, repoId, phase: 'cancelled', text: partial });
        }
        await useApp.getState().persist();
        useApp.getState().notify('info', i18n.t('workbench:composer.stoppedToast'));
      } else {
        useApp.getState().applyMessageStream({ requestId, repoId, phase: 'error', text: '' });
        useApp.getState().setError(e);
      }
    }
  }

  return (
    <>
      <div
        ref={sashRef}
        className="composer-sash"
        role="separator"
        tabIndex={0}
        aria-orientation="horizontal"
        aria-label={t('composer.resizeHeightAria')}
        aria-valuemin={COMPOSER_MIN_HEIGHT}
        aria-valuenow={Math.max(COMPOSER_MIN_HEIGHT, Math.round(composerHeight))}
        title={t('composer.resizeHeightTitle')}
        onPointerDown={startComposerResize}
        onDoubleClick={() => {
          syncEffectiveHeight(COMPOSER_DEFAULT_HEIGHT);
          if (preferredHeightRef.current !== COMPOSER_DEFAULT_HEIGHT) {
            onComposerHeightChange(COMPOSER_DEFAULT_HEIGHT);
          }
        }}
        onKeyDown={(event) => {
          if (
            event.key === 'ArrowUp' ||
            event.key === 'ArrowDown' ||
            event.key === 'Home' ||
            event.key === 'End'
          ) {
            event.preventDefault();
            const textareaEl = textareaRef.current;
            const scrollEl = panelScrollRef.current;
            const currentPx = Math.round(
              textareaEl?.getBoundingClientRect().height ?? preferredHeightRef.current,
            );
            const maxH =
              textareaEl && scrollEl
                ? resolveComposerMaxHeight({
                    scrollHeight: scrollEl.getBoundingClientRect().height,
                    textareaHeight: currentPx,
                  })
                : Math.max(COMPOSER_MIN_HEIGHT, currentPx);
            const next = stepComposerHeight({
              currentPx,
              maxPx: maxH,
              key: event.key,
              stepPx: event.shiftKey ? 40 : 16,
            });
            if (next !== currentPx) {
              syncEffectiveHeight(next);
              onComposerHeightChange(next);
            }
          }
        }}
      />
      <section className="composer message-card" aria-label={t('composer.ariaLabel')}>
        <div
          ref={composerTabsRef}
          className="composer-repos has-indicator"
          role="tablist"
          aria-label={t('composer.selectRepoAria')}
        >
          <span ref={composerIndRef} className="repo-tab-indicator" aria-hidden="true" />
          {repositories.map((repo) => {
            const cnt = statuses[repo.id]?.entries.filter(isStaged).length ?? 0;
            const hasText = Boolean(drafts[repo.id]?.text.trim());
            const dotClass = cnt > 0 ? (hasText ? 'ready' : 'need') : '';
            const isCurrent = repo.id === activeRepo.id;
            return (
              <button
                key={repo.id}
                role="tab"
                aria-selected={isCurrent}
                className={`repo-tab ${isCurrent ? 'active' : ''}`}
                title={t('composer.repoTabTitle', { name: repo.displayName, count: cnt })}
                onClick={() => onSelectRepo(repo.id)}
              >
                <span className={`rt-dot ${dotClass}`} />
                <span>{repo.displayName}</span>
                {cnt > 0 && <span className="rt-cnt">{cnt}</span>}
              </button>
            );
          })}
        </div>

        <div className={`composer-box ${generating ? 'generating' : ''}`}>
          <textarea
            ref={textareaRef}
            aria-label={t('composer.textareaAria', { name: activeRepo.displayName })}
            rows={3}
            value={draft.text}
            readOnly={generating}
            placeholder={t('composer.textareaPlaceholder', { name: activeRepo.displayName })}
            onChange={(e) => {
              if (!generating) useApp.getState().edit(activeRepo.id, e.target.value);
            }}
            spellCheck={false}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === 'Enter' && canCommit) {
                event.preventDefault();
                void submit([activeRepo], false);
              }
            }}
          />
          <div className="message-tools">
            {generating ? (
              <button
                className="tool-chip stop"
                data-testid="stop-generate-btn"
                disabled={cancelling}
                title={t('composer.stopGenerateTitle')}
                onClick={() => cancelGenerate(activeRepo.id)}
              >
                {cancelling ? <span className="mini-spinner" /> : <Square size={10} fill="currentColor" />}
                {cancelling ? t('composer.stoppingGenerate') : t('composer.stopGenerate')}
              </button>
            ) : (
              <button
                className="tool-chip ai"
                data-testid="generate-message-btn"
                disabled={!staged || !profileId || repoBusy || closing}
                onClick={() => void generate(activeRepo.id)}
              >
                <Sparkles size={12} />
                {t('composer.generate')}
              </button>
            )}
            <button
              className="tool-chip"
              data-testid="open-rules-btn"
              disabled={generating}
              onClick={() => editRule(activeRepo)}
            >
              <Settings2 size={12} />
              {t('composer.rules')}
            </button>
            {!generating && draft.previousText !== undefined && (
              <button
                className="tool-chip restore"
                data-testid="restore-draft-btn"
                title={t('composer.restoreDraftTitle')}
                onClick={() => {
                  useApp.getState().restorePreviousDraft(activeRepo.id);
                  useApp.getState().notify('info', i18n.t('workbench:composer.restoredDraftToast'));
                }}
              >
                <RotateCcw size={11} />
                {t('composer.restoreDraft')}
              </button>
            )}
            {generating && !cancelling && (
              <span className="composer-gen-status" aria-live="polite">
                <span className="mini-spinner" />
                {draft.genPhase === 'streaming'
                  ? t('composer.streamingProgress', { seconds: elapsedSeconds, chars: draft.text.length })
                  : t('composer.preparingProgress', { seconds: elapsedSeconds })}
              </span>
            )}
            <span className="spacer" />
            <span className="composer-kbd">{platform === 'darwin' ? '⌘↵' : 'Ctrl+↵'}</span>
          </div>
        </div>

        <footer>
          <button
            className="btn primary"
            disabled={!canCommit}
            onClick={() => void submit([activeRepo], false)}
          >
            <GitCommitHorizontal size={14} />
            {t('composer.commit')}
          </button>
          <button className="btn" disabled={!canCommit} onClick={() => void submit([activeRepo], true)}>
            <Upload size={14} />
            {t('composer.commitAndPush')}
          </button>
        </footer>

        {readyRepos.length >= 2 && (
          <div className="batch-commit-bar">
            <span>{t('composer.readyReposCount', { count: readyRepos.length })}</span>
            <button className="text-button" disabled={closing} onClick={() => void submit(readyRepos, false)}>
              {t('composer.batchCommit', { count: readyRepos.length })}
            </button>
          </div>
        )}
      </section>
    </>
  );
}

export default function App() {
  const { t } = useTranslation(['workbench', 'common', 'errors']);
  const ready = useApp((s) => s.ready);
  const windowLabel = useApp((s) => s.windowLabel);
  const openedWorkspaces = useApp((s) => s.openedWorkspaces);
  const capabilities = useApp((s) => s.capabilities);
  const workspaces = useApp((s) => s.workspaces);
  const activeId = useApp((s) => s.activeId);
  const repositories = useApp((s) => s.repositories);
  const reposLoading = useApp((s) => s.reposLoading);
  const activeReposLoaded = useApp((s) => Boolean(s.activeId && s.activeId in s.repoLists));
  const statuses = useApp((s) => s.statuses);
  const profiles = useApp((s) => s.profiles);
  const profileId = useApp((s) => s.profileId);
  const selectedModel = useApp((s) => s.selectedModel);
  const multiModelEnabled = useApp((s) => s.multiModelEnabled);
  const selectedModels = useApp((s) => s.selectedModels);
  const theme = useApp((s) => s.theme);
  const accent = useApp((s) => s.accent);
  const rawUi = useApp((s) => s.workspaceUi[s.activeId]);
  const storeReports = useApp((s) => s.reports);
  const tasks = useApp((s) => s.tasks[s.activeId] ?? EMPTY_TASKS);
  const sessionFailure = useApp((s) => s.sessionFailures[s.activeId] ?? null);
  const skills = useApp((s) => s.skills);
  const trustedRepoIds = useApp((s) => s.trustedRepoIds);
  const closing = useApp((s) => s.closing);
  const busyReviewStart = useApp((s) => Boolean(s.busy.reviewStart));
  const hasBackgroundReview = useApp((s) =>
    Object.values(s.tasks)
      .flat()
      .some((t) => ['capturing', 'running', 'finalizing'].includes(t.state)),
  );

  const activeWorkspace = useMemo(() => workspaces.find((w) => w.id === activeId), [workspaces, activeId]);
  const gitAvailable = Boolean(capabilities?.git);
  const effectiveRepos = useMemo(() => (gitAvailable ? repositories : []), [gitAvailable, repositories]);
  const hasGitRepos = effectiveRepos.length > 0;
  const activeWorkspaceTrusted = useMemo(
    () =>
      effectiveRepos.length > 0 &&
      effectiveRepos.every((repo) => trustedRepoIds.includes(repo.commonDirectoryIdentity)),
    [effectiveRepos, trustedRepoIds],
  );
  const knownHasGitRepos =
    gitAvailable &&
    (reposLoading || !activeReposLoaded
      ? (activeWorkspace?.repositoryIds.length ?? 0) > 0
      : repositories.length > 0);
  const ui = useMemo(
    () => resolveWorkspaceUi(rawUi, knownHasGitRepos ? 'commit' : 'files'),
    [rawUi, knownHasGitRepos],
  );
  const platform = window.collate.platform;

  const [preview, setPreview] = useState<PreviewTarget | null>(null),
    [settingsTab, setSettingsTab] = useState<SettingsTab | null>(null),
    [ruleRepo, setRuleRepo] = useState<Repository | null>(null),
    [retainedReport, setRetainedReport] = useState<ReportData | null>(null),
    [keptReportIds, setKeptReportIds] = useState<string[]>([]),
    [maximized, setMaximized] = useState(false),
    [fullScreen, setFullScreen] = useState(false),
    [selectedReport, setSelectedReport] = useState<SelectedReportRef | null>(null),
    [activeRepoId, setActiveRepoId] = useState(''),
    [query, setQuery] = useState(''),
    [explorerQuery, setExplorerQuery] = useState(''),
    [filesRefreshToken, setFilesRefreshToken] = useState(0),
    [explorerCollapseToken, setExplorerCollapseToken] = useState(0),
    [explorerHasExpanded, setExplorerHasExpanded] = useState(false),
    [reviewCommits, setReviewCommits] = useState<CommitReviewSelection[]>([]),
    [commitFilesMap, setCommitFilesMap] = useState<Record<string, SnapshotFile[]>>({}),
    [showCommitReady, setShowCommitReady] = useState(false),
    [reviewRepos, setReviewRepos] = useState<CodebaseReviewSelection[]>([]),
    [showRepoReady, setShowRepoReady] = useState(false),
    [repoTrees, setRepoTrees] = useState<Record<string, RepositoryTree>>({}),
    [repoTreeLoading, setRepoTreeLoading] = useState<Record<string, boolean>>({}),
    [expandedDirRepos, setExpandedDirRepos] = useState<Set<string>>(() => new Set()),
    [dirQueries, setDirQueries] = useState<Record<string, string>>({}),
    [resetTarget, setResetTarget] = useState<ResetTarget | null>(null),
    [resetBusy, setResetBusy] = useState(false),
    [pushFailQueue, setPushFailQueue] = useState<PushFailContext[]>([]),
    [pushModalBusy, setPushModalBusy] = useState<'push' | 'reset' | null>(null),
    [pushModalError, setPushModalError] = useState<string | null>(null),
    [readyCompletedReport, setReadyCompletedReport] = useState<SelectedReportRef | null>(null),
    [panelRefreshing, setPanelRefreshing] = useState(false),
    [historyRefreshToken, setHistoryRefreshToken] = useState(0),
    [reportRefreshToken, setReportRefreshToken] = useState(0),
    [focusedBatchTaskId, setFocusedBatchTaskId] = useState<string | null>(null),
    [selectedBatchTask, setSelectedBatchTask] = useState<{
      workspaceId: string;
      batchId: string;
      taskId: string;
    } | null>(null),
    [reportCacheBump, setReportCacheBump] = useState(0),
    [retryingTaskIds, setRetryingTaskIds] = useState<Set<string>>(() => new Set()),
    [resumingTaskIds, setResumingTaskIds] = useState<Set<string>>(() => new Set()),
    [batchTrackers, setBatchTrackers] = useState<Record<string, SessionBatchTracker>>({}),
    [settledBatchByWorkspace, setSettledBatchByWorkspace] = useState<Record<string, string>>({}),
    [settledBatchIds, setSettledBatchIds] = useState<Set<string>>(() => new Set());
  const pushRetrySeqRef = useRef(0);
  const resetSeqRef = useRef(0);
  const resetBusyRef = useRef(false);
  const resetTargetRef = useRef<ResetTarget | null>(resetTarget);
  resetTargetRef.current = resetTarget;
  const panelRefreshSeqRef = useRef(0);
  /** 记录本会话主动发起的审查任务 ID，用于任务完成时准确自动打开新报告且免疫轮询竞态。 */
  const sessionReviewTasksRef = useRef<Set<string>>(new Set());
  /** 多模型独立审查批次的启动参数：保留至用户重跑/返回，以支持结算后仍可对失败或已停止模型同快照重试。 */
  const batchContextRef = useRef<
    Record<
      string,
      {
        workspaceId: string;
        repositories: ParamsMap['reviews.start']['repositories'];
        skillId?: string;
        intent: string;
      }
    >
  >({});
  /** 单源批次跟踪状态 ref（与 batchTrackers 同步，供事件回调实时读取避免竞态）。 */
  const batchTrackersRef = useRef<Record<string, SessionBatchTracker>>(batchTrackers);
  const settledBatchIdsRef = useRef<Set<string>>(settledBatchIds);
  const retryingTaskIdsRef = useRef<Set<string>>(new Set());
  const resumingTaskIdsRef = useRef<Set<string>>(new Set());
  const updateBatchTrackers = useCallback(
    (updater: (prev: Record<string, SessionBatchTracker>) => Record<string, SessionBatchTracker>) => {
      const next = updater(batchTrackersRef.current);
      if (next === batchTrackersRef.current) return next;
      batchTrackersRef.current = next;
      setBatchTrackers(next);
      return next;
    },
    [],
  );
  const markBatchSettled = useCallback((batchId: string) => {
    if (settledBatchIdsRef.current.has(batchId)) return;
    const next = new Set(settledBatchIdsRef.current);
    next.add(batchId);
    settledBatchIdsRef.current = next;
    setSettledBatchIds(next);
  }, []);
  const unmarkBatchSettled = useCallback((batchId: string) => {
    if (!settledBatchIdsRef.current.has(batchId)) return;
    const next = new Set(settledBatchIdsRef.current);
    next.delete(batchId);
    settledBatchIdsRef.current = next;
    setSettledBatchIds(next);
  }, []);
  /** 后台工作空间在本会话新完成的审查报告，切回该工作空间时自动展示一次。 */
  const pendingSessionReportsRef = useRef<Record<string, string>>({});
  const selectedReportRef = useRef<SelectedReportRef | null>(selectedReport);
  const selectedBatchTaskRef = useRef<{
    workspaceId: string;
    batchId: string;
    taskId: string;
  } | null>(selectedBatchTask);
  const focusedBatchTaskIdRef = useRef<string | null>(focusedBatchTaskId);
  const previewRef = useRef<PreviewTarget | null>(preview);
  const commitFilesMapRef = useRef<Record<string, SnapshotFile[]>>(commitFilesMap);
  const commitFilesInflightRef = useRef<Set<string>>(new Set());
  const repoTreesRef = useRef<Record<string, RepositoryTree>>(repoTrees);
  const repoTreeInflightRef = useRef<Set<string>>(new Set());
  const expandedDirReposRef = useRef<Set<string>>(expandedDirRepos);
  const reviewToastsRef = useRef<Array<{ toastId: string; workspaceId: string; reportIds: string[] }>>([]);
  useLayoutEffect(() => {
    selectedReportRef.current = selectedReport;
    selectedBatchTaskRef.current = selectedBatchTask;
    focusedBatchTaskIdRef.current = focusedBatchTaskId;
    previewRef.current = preview;
    commitFilesMapRef.current = commitFilesMap;
    repoTreesRef.current = repoTrees;
    expandedDirReposRef.current = expandedDirRepos;
  }, [
    selectedReport,
    selectedBatchTask,
    focusedBatchTaskId,
    preview,
    commitFilesMap,
    repoTrees,
    expandedDirRepos,
  ]);
  const activePushFail = pushFailQueue[0] ?? null;

  const commitMode = hasGitRepos && reviewCommits.length > 0;
  const repoMode = !commitMode && (!knownHasGitRepos || reviewRepos.length > 0);
  const hasWorkspaceTarget = reviewRepos.some((item) => item.targetKind === 'workspace');
  const codebaseReadyVisible = !commitMode && (!knownHasGitRepos || (repoMode && showRepoReady));

  const reportId = resolveActiveReportId(selectedReport, activeId);
  const directReport = useMemo(() => {
    if (!reportId) return null;
    const cached = storeReports[reportId];
    return cached && cached.workspaceId === activeId ? cached : null;
  }, [reportId, storeReports, activeId]);
  if (directReport && directReport !== retainedReport) {
    setRetainedReport(directReport);
  } else if (!reportId && retainedReport !== null) {
    setRetainedReport(null);
  } else if (retainedReport && retainedReport.workspaceId !== activeId) {
    setRetainedReport(null);
  }
  const report =
    directReport ?? (reportId && retainedReport?.workspaceId === activeId ? retainedReport : null);
  const failure = activeSessionFailure(sessionFailure, Boolean(report));
  const inflightReportGetsRef = useRef<Set<string>>(new Set());
  const reportScrollTopRef = useRef<Map<string, number>>(new Map());
  const activeRenderedReportIdRef = useRef<string | null>(null);
  const centerScroll = useRef<HTMLDivElement>(null);
  const shellRef = useRef<HTMLDivElement>(null);
  const railRef = useRef<HTMLElement>(null);
  const railPillRef = useRef<HTMLSpanElement>(null);
  const railBarRef = useRef<HTMLSpanElement>(null);
  const railInitRef = useRef(false);
  const prevSidebarRef = useRef<'files' | 'commit' | 'history' | 'reports'>(ui.sidebar);
  const panelRef = useRef<HTMLElement>(null);
  const panelInnerRef = useRef<HTMLDivElement>(null);
  const panelScrollRef = useRef<HTMLDivElement>(null);
  const workbenchRef = useRef<HTMLElement>(null);
  const resizerRef = useRef<HTMLDivElement>(null);
  const collapseAnimRef = useRef({
    initialized: false,
    progress: ui.collapsed ? 1 : 0,
    target: ui.collapsed ? 1 : 0,
    startP: ui.collapsed ? 1 : 0,
    animStart: 0,
    rafId: 0,
    lastCollapsed: ui.collapsed,
  });
  const trigger = useRef<HTMLElement | null>(null);
  const initialized = useRef(false);

  const repos = useMemo(
    () => effectiveRepos.filter((r) => statuses[r.id]?.entries.some(isStaged)),
    [effectiveRepos, statuses],
  );
  const stagedItems = useMemo(
    () =>
      repos.flatMap((repo) =>
        (statuses[repo.id]?.entries.filter(isStaged) ?? []).map((entry) => ({ repo, entry })),
      ),
    [repos, statuses],
  );
  const fileCount = stagedItems.length;

  useEffect(() => {
    if (!effectiveRepos.length) {
      if (activeRepoId) setActiveRepoId('');
      return;
    }
    if (!effectiveRepos.some((r) => r.id === activeRepoId)) {
      setActiveRepoId(repos[0]?.id ?? effectiveRepos[0].id);
    }
  }, [effectiveRepos, activeRepoId, repos]);

  // 仓库目录被外部删除或 Git 不可用后，同步收起失效仓库范围、预览抽屉与关联弹窗（保留当前工作空间目录目标）。
  useEffect(() => {
    if (reposLoading || (gitAvailable && activeId && !activeReposLoaded)) return;
    const validIds = new Set(effectiveRepos.map((r) => r.id));
    setReviewRepos((prev) => {
      const next = prev.filter((item) =>
        item.targetKind === 'workspace' ? item.repoId === activeId : validIds.has(item.repoId),
      );
      if (next.length === prev.length) return prev;
      if (next.length === 0) setShowRepoReady(false);
      return next;
    });
    setReviewCommits((prev) => {
      const next = prev.filter((item) => validIds.has(item.repoId));
      if (next.length === prev.length) return prev;
      if (next.length === 0) setShowCommitReady(false);
      return next;
    });
    setExpandedDirRepos((prev) => {
      let changed = false;
      const next = new Set<string>();
      for (const id of prev) {
        if (validIds.has(id) || id === activeId) next.add(id);
        else changed = true;
      }
      return changed ? next : prev;
    });
    setDirQueries((prev) => {
      let changed = false;
      const next: Record<string, string> = {};
      for (const [id, value] of Object.entries(prev)) {
        if (validIds.has(id) || id === activeId) next[id] = value;
        else changed = true;
      }
      return changed ? next : prev;
    });
    setPreview((current) =>
      current && (current.kind === 'change' || current.kind === 'commit') && !validIds.has(current.repoId)
        ? null
        : current,
    );
    setRuleRepo((current) => (current && !validIds.has(current.id) ? null : current));
    if (resetTargetRef.current && !validIds.has(resetTargetRef.current.repoId)) {
      resetSeqRef.current++;
      resetBusyRef.current = false;
      setResetBusy(false);
      setResetTarget(null);
    }
    setPushFailQueue((prev) => {
      const next = prev.filter((item) => validIds.has(item.repoId));
      return next.length === prev.length ? prev : next;
    });
  }, [effectiveRepos, reposLoading, gitAvailable, activeReposLoaded, activeId]);

  // 活动栏滑移指示条与面板方向切换（模式 g）
  useLayoutEffect(() => {
    const rail = railRef.current;
    const pill = railPillRef.current;
    const bar = railBarRef.current;
    if (rail && pill && bar) {
      const btn = rail.querySelector<HTMLButtonElement>(`[data-rail-tab="${ui.sidebar}"]`);
      if (btn) {
        const reduced = prefersReducedMotion();
        const animate = railInitRef.current && !reduced;
        const transition = animate
          ? `transform 240ms ${MOTION_EASE}, opacity 160ms ease`
          : reduced
            ? 'opacity 150ms ease'
            : 'none';
        pill.style.transition = transition;
        bar.style.transition = transition;
        const op = ui.collapsed ? '0' : '1';
        pill.style.opacity = op;
        bar.style.opacity = op;
        pill.style.transform = `translate3d(0, ${btn.offsetTop}px, 0)`;
        bar.style.transform = `translate3d(0, ${btn.offsetTop + 7}px, 0)`;
        railInitRef.current = true;
      }
    }

    const order: Array<'files' | 'commit' | 'history' | 'reports'> = [
      'files',
      'commit',
      'history',
      'reports',
    ];
    const prevIdx = order.indexOf(prevSidebarRef.current);
    const nextIdx = order.indexOf(ui.sidebar);
    if (prevIdx !== nextIdx && !ui.collapsed && panelScrollRef.current) {
      const dir = nextIdx > prevIdx ? 1 : -1;
      const reduced = prefersReducedMotion();
      safeAnimate(
        panelScrollRef.current,
        reduced
          ? [{ opacity: 0 }, { opacity: 1 }]
          : [
              { opacity: 0, transform: `translate3d(0, ${dir * 10}px, 0)` },
              { opacity: 1, transform: 'translate3d(0, 0, 0)' },
            ],
        { duration: reduced ? REDUCED_FADE_MS : 210, easing: MOTION_EASE },
      );
    }
    prevSidebarRef.current = ui.sidebar;
  }, [ui.sidebar, ui.collapsed]);

  // 左侧栏纯 GPU 收展（模式 c + 教程模块 3.1/3.5）：
  // 绝不每帧动画 width/grid-template-columns，全程仅驱动 transform 与 opacity，保护 Monaco 不卡顿且支持中途任意折返。
  useLayoutEffect(() => {
    const anim = collapseAnimRef.current;
    if (!anim.initialized) {
      anim.initialized = true;
      anim.progress = ui.collapsed ? 1 : 0;
      anim.target = anim.progress;
      anim.lastCollapsed = ui.collapsed;
      return;
    }
    if (anim.lastCollapsed === ui.collapsed) return;
    anim.lastCollapsed = ui.collapsed;

    const shell = shellRef.current;
    const panel = panelRef.current;
    const panelInner = panelInnerRef.current;
    const workbench = workbenchRef.current;
    const resizer = resizerRef.current;
    if (!shell || !panel || !panelInner) return;

    if (anim.rafId) {
      window.cancelAnimationFrame(anim.rafId);
      anim.rafId = 0;
    }

    const nextTarget = ui.collapsed ? 1 : 0;
    const panelW = Math.max(256, Math.min(500, ui.leftWidth));
    const reduced = prefersReducedMotion();
    const statusGroup = workbench?.querySelector<HTMLElement>('.wb-status-group') ?? null;
    const centerBodies = workbench
      ? [...workbench.querySelectorAll<HTMLElement>('.report-scroll > *, .welcome > *, .empty')]
      : [];

    anim.startP = anim.progress;
    anim.target = nextTarget;
    anim.animStart = performance.now();
    shell.classList.add('is-panel-animating');

    const applyFrame = (p: number) => {
      anim.progress = p;
      if (reduced) {
        panel.style.transform = 'translate3d(0, 0, 0)';
        panelInner.style.opacity = Math.max(0, Math.min(1, 1 - p)).toFixed(3);
        return;
      }
      const offset = (1 - p) * panelW;
      panel.style.transform = `translate3d(${(-p * panelW).toFixed(2)}px, 0, 0)`;
      panelInner.style.opacity = Math.max(0, Math.min(1, 1 - p / 0.42)).toFixed(3);
      if (statusGroup) statusGroup.style.transform = `translate3d(${offset.toFixed(2)}px, 0, 0)`;
      for (const el of centerBodies) {
        el.style.transform = `translate3d(${(offset / 2).toFixed(2)}px, 0, 0)`;
      }
      if (resizer) {
        resizer.style.transform = `translate3d(${(-p * panelW).toFixed(2)}px, 0, 0)`;
        resizer.style.opacity = Math.max(0, Math.min(1, 1 - p)).toFixed(3);
      }
    };

    const cleanup = () => {
      shell.classList.remove('is-panel-animating');
      panel.style.transform = '';
      panelInner.style.opacity = '';
      if (statusGroup) statusGroup.style.transform = '';
      for (const el of centerBodies) el.style.transform = '';
      if (resizer) {
        resizer.style.transform = '';
        resizer.style.opacity = '';
      }
    };

    applyFrame(anim.startP);
    const duration = reduced
      ? REDUCED_FADE_MS
      : Math.max(120, Math.round(280 * Math.max(0.35, Math.abs(anim.target - anim.startP))));

    const tick = (now: number) => {
      const t = Math.max(0, Math.min(1, (now - anim.animStart) / duration));
      const p = anim.startP + (anim.target - anim.startP) * (reduced ? t : easeStandard(t));
      applyFrame(p);
      if (t < 1) {
        anim.rafId = window.requestAnimationFrame(tick);
      } else {
        anim.rafId = 0;
        anim.progress = anim.target;
        cleanup();
      }
    };
    anim.rafId = window.requestAnimationFrame(tick);

    return () => {
      if (anim.rafId) {
        window.cancelAnimationFrame(anim.rafId);
        anim.rafId = 0;
      }
    };
    // 仅响应折叠态切换；拖拽调整 leftWidth 属于静态豁免，绝不触发动画
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ui.collapsed]);

  const activeTasks = useMemo(() => activeWorkspaceReviewTasks(tasks), [tasks]);
  const task = activeTasks[0] ?? tasks[0];
  const running = activeTasks.length > 0;
  const runningBatchId = useMemo(
    () => activeTasks.find((item) => item.batchId)?.batchId ?? null,
    [activeTasks],
  );
  const settledBatchId =
    !running && !showCommitReady && !showRepoReady ? (settledBatchByWorkspace[activeId] ?? null) : null;
  const isInitialMultiBatchRunning = Boolean(
    running && runningBatchId && !settledBatchIds.has(runningBatchId),
  );
  const displayBatchTasks = useMemo(() => {
    if (!isInitialMultiBatchRunning || !runningBatchId) return EMPTY_TASKS;
    const tracker = batchTrackers[runningBatchId];
    if (tracker) {
      return resolveBatchVisibleTasks(tracker, tasks);
    }
    return tasks
      .filter((item) => item.batchId === runningBatchId)
      .sort((a, b) => (a.model ?? '').localeCompare(b.model ?? '') || a.taskId.localeCompare(b.taskId));
  }, [isInitialMultiBatchRunning, runningBatchId, batchTrackers, tasks]);
  const isMultiBatchRunning = isInitialMultiBatchRunning && displayBatchTasks.length > 1;
  const focusedBatchTask = useMemo(() => {
    if (!isMultiBatchRunning) return null;
    return (
      displayBatchTasks.find((item) => item.taskId === focusedBatchTaskId) ?? displayBatchTasks[0] ?? null
    );
  }, [isMultiBatchRunning, displayBatchTasks, focusedBatchTaskId]);
  const batchDoneCount = useMemo(
    () => displayBatchTasks.filter((item) => item.state === 'completed').length,
    [displayBatchTasks],
  );
  const reportBatchId =
    report && typeof report.metadata?.batchId === 'string' && report.metadata.batchId
      ? report.metadata.batchId
      : null;
  const activeBatchTaskRef =
    selectedBatchTask && selectedBatchTask.workspaceId === activeId ? selectedBatchTask : null;
  const resumedRunningBatchId =
    running && runningBatchId && settledBatchIds.has(runningBatchId) ? runningBatchId : null;
  const effectiveBatchTaskRef = useMemo(() => {
    if (activeBatchTaskRef) return activeBatchTaskRef;
    if (report) return null;
    if (resumedRunningBatchId && activeTasks[0]) {
      return { workspaceId: activeId, batchId: resumedRunningBatchId, taskId: activeTasks[0].taskId };
    }
    if (!running && settledBatchId) {
      const tracker = batchTrackers[settledBatchId];
      if (tracker) {
        const visible = resolveBatchVisibleTasks(tracker, tasks);
        const first = visible.find((t) => t.state === 'failed') ?? visible[0];
        if (first) return { workspaceId: activeId, batchId: settledBatchId, taskId: first.taskId };
      }
    }
    return null;
  }, [
    activeBatchTaskRef,
    report,
    resumedRunningBatchId,
    activeTasks,
    activeId,
    running,
    settledBatchId,
    batchTrackers,
    tasks,
  ]);
  const activeSettledBatchId = reportBatchId ?? effectiveBatchTaskRef?.batchId ?? settledBatchId ?? null;
  const activeSettledTracker = activeSettledBatchId ? (batchTrackers[activeSettledBatchId] ?? null) : null;
  const batchToolbarTabs = useMemo(() => {
    if (isMultiBatchRunning || (!report && !effectiveBatchTaskRef)) return [];
    return resolveBatchToolbarTabs({
      tracker: activeSettledTracker,
      liveTasks: tasks,
      reportBatchReports: report?.batchReports,
    });
  }, [isMultiBatchRunning, report, effectiveBatchTaskRef, activeSettledTracker, tasks]);
  const batchKeepAliveAllowedIds = useMemo(() => {
    if (!report) return null;
    const ids = new Set<string>([report.id]);
    for (const tab of batchToolbarTabs) {
      if (tab.kind === 'report') ids.add(tab.reportId);
    }
    return ids;
  }, [report, batchToolbarTabs]);
  const nextKeptReportIds = useMemo(
    () => touchReportKeepAlive(keptReportIds, report?.id ?? null, batchKeepAliveAllowedIds, 6),
    [keptReportIds, report?.id, batchKeepAliveAllowedIds],
  );
  if (nextKeptReportIds !== keptReportIds) {
    setKeptReportIds(nextKeptReportIds);
  }
  const keptReports = useMemo(() => {
    if (!report) return [];
    const list: ReportData[] = [];
    const seen = new Set<string>();
    for (const id of nextKeptReportIds) {
      const candidate = id === report.id ? report : storeReports[id];
      if (candidate && candidate.workspaceId === activeId && !seen.has(candidate.id)) {
        seen.add(candidate.id);
        list.push(candidate);
      }
    }
    if (!seen.has(report.id)) list.push(report);
    return list;
  }, [report, nextKeptReportIds, storeReports, activeId]);
  const activeBatchTask = useMemo(() => {
    if (isMultiBatchRunning || report || !effectiveBatchTaskRef) return null;
    const tracker = batchTrackers[effectiveBatchTaskRef.batchId];
    if (tracker) {
      const visible = resolveBatchVisibleTasks(tracker, tasks);
      return visible.find((item) => item.taskId === effectiveBatchTaskRef.taskId) ?? null;
    }
    return tasks.find((item) => item.taskId === effectiveBatchTaskRef.taskId) ?? null;
  }, [isMultiBatchRunning, report, effectiveBatchTaskRef, batchTrackers, tasks]);
  const isSettledBatchTaskView = !isMultiBatchRunning && !report && Boolean(activeBatchTask);
  const activeBatchTaskRunning = Boolean(
    activeBatchTask && ACTIVE_REVIEW_STATES.includes(activeBatchTask.state),
  );
  const isViewingSameBatchResume = Boolean(
    running &&
    runningBatchId &&
    activeSettledBatchId === runningBatchId &&
    settledBatchIds.has(runningBatchId),
  );
  const focusedEarlyReportId =
    isMultiBatchRunning && focusedBatchTask?.state === 'completed' && focusedBatchTask.reportId
      ? focusedBatchTask.reportId
      : null;
  const focusedEarlyReport = focusedEarlyReportId ? (storeReports[focusedEarlyReportId] ?? null) : null;
  const fetchReportToCache = useCallback((targetReportId: string, notifyError: boolean) => {
    if (!targetReportId || useApp.getState().reports[targetReportId]) return;
    if (inflightReportGetsRef.current.has(targetReportId)) return;
    inflightReportGetsRef.current.add(targetReportId);
    void call(window.collate.reports.get({ reportId: targetReportId }))
      .then((r) => {
        useApp.setState((s) => ({ reports: { ...s.reports, [r.id]: r } }));
      })
      .catch((error) => {
        if (notifyError) useApp.getState().setError(error);
      })
      .finally(() => {
        inflightReportGetsRef.current.delete(targetReportId);
      });
  }, []);
  useEffect(() => {
    if (focusedEarlyReportId) fetchReportToCache(focusedEarlyReportId, true);
  }, [focusedEarlyReportId, reportCacheBump, fetchReportToCache]);
  // 运行中多模型批次内任一模型刚完成时，后台静默预取其报告，点击该模型卡片时可 0ms 瞬切无转圈闪白。
  useEffect(() => {
    if (!isMultiBatchRunning) return;
    for (const item of displayBatchTasks) {
      if (item.state === 'completed' && item.reportId) {
        fetchReportToCache(item.reportId, false);
      }
    }
  }, [isMultiBatchRunning, displayBatchTasks, reportCacheBump, fetchReportToCache]);
  // 查看多模型审查报告时，后台静默预取同批次其余模型的报告，首次切换模型无需等待 IPC 往返。
  useEffect(() => {
    if (batchToolbarTabs.length <= 1) return;
    for (const tab of batchToolbarTabs) {
      if (tab.kind === 'report' && tab.reportId !== reportId) {
        fetchReportToCache(tab.reportId, false);
      }
    }
  }, [batchToolbarTabs, reportId, reportCacheBump, fetchReportToCache]);

  const runningStartedAtMapRef = useRef<Map<string, number>>(new Map());
  const [runningTimer, setRunningTimer] = useState<{ taskId: string; startedAt: number } | null>(null);
  useEffect(() => {
    if (!activeTasks.length) {
      setRunningTimer(null);
      return;
    }
    const observedAt = Date.now();
    for (const item of activeTasks) {
      const orchStart = item.orchestration?.startedAt;
      const fallbackStart =
        typeof item.elapsedMs === 'number' && item.elapsedMs > 0 ? observedAt - item.elapsedMs : observedAt;
      const resolved = orchStart ?? runningStartedAtMapRef.current.get(item.taskId) ?? fallbackStart;
      runningStartedAtMapRef.current.set(item.taskId, resolved);
    }
    const primary = focusedBatchTask ?? (activeBatchTaskRunning ? activeBatchTask : null) ?? task;
    if (primary && ACTIVE_REVIEW_STATES.includes(primary.state)) {
      const fallbackStart =
        typeof primary.elapsedMs === 'number' && primary.elapsedMs > 0
          ? observedAt - primary.elapsedMs
          : observedAt;
      const resolved =
        primary.orchestration?.startedAt ??
        runningStartedAtMapRef.current.get(primary.taskId) ??
        fallbackStart;
      setRunningTimer((prev) =>
        prev?.taskId === primary.taskId && prev.startedAt === resolved
          ? prev
          : { taskId: primary.taskId, startedAt: resolved },
      );
    } else {
      setRunningTimer(null);
    }
  }, [
    activeTasks,
    focusedBatchTask?.taskId,
    focusedBatchTask?.state,
    focusedBatchTask?.orchestration?.startedAt,
    focusedBatchTask?.elapsedMs,
    activeBatchTask?.taskId,
    activeBatchTask?.state,
    activeBatchTask?.orchestration?.startedAt,
    activeBatchTask?.elapsedMs,
    activeBatchTaskRunning,
    task?.taskId,
    task?.orchestration?.startedAt,
    task?.elapsedMs,
  ]);
  const primaryActiveTask = focusedBatchTask ?? (activeBatchTaskRunning ? activeBatchTask : null) ?? task;
  const activeReviewStartedAt =
    primaryActiveTask?.orchestration?.startedAt ??
    (runningTimer && primaryActiveTask && runningTimer.taskId === primaryActiveTask.taskId
      ? runningTimer.startedAt
      : null);
  const selectedSkill =
    ui.skillId === BUILTIN_DEPENDENCY_SECURITY_SKILL_ID
      ? { id: BUILTIN_DEPENDENCY_SECURITY_SKILL_ID, name: t('workbench:workbench.dependencySecuritySkill') }
      : (skills.find((s) => s.id === ui.skillId && s.enabled) ?? null);
  const currentProfile = profiles.find((p) => p.id === profileId);
  const activeModel = useMemo(() => {
    if (!currentProfile) return '';
    const models = profileModels(currentProfile.config);
    return selectedModel && models.includes(selectedModel) ? selectedModel : currentProfile.config.model;
  }, [currentProfile, selectedModel]);
  const activeSelections = useMemo(
    () =>
      sanitizeSelectedModels(
        selectedModels,
        profiles,
        profileId && activeModel ? { profileId, model: activeModel } : null,
      ),
    [selectedModels, profiles, profileId, activeModel],
  );
  const isMultiModel = multiModelEnabled && activeSelections.length > 1;
  const hasReviewTargetConfigured = isMultiModel ? activeSelections.length > 0 : Boolean(profileId);
  const handleToggleModel = useCallback((targetProfileId: string, model: string) => {
    const store = useApp.getState();
    const status = store.toggleModelSelection(targetProfileId, model);
    if (status === 'min_one') {
      store.notify('info', i18n.t('workbench:workbench.multiModelMinOneToast'), {
        id: 'multi-model-min',
        ttl: 3000,
      });
    } else if (status === 'max_reached') {
      store.notify(
        'warning',
        i18n.t('workbench:workbench.multiModelMaxLimitToast', { max: MAX_MULTI_REVIEW_MODELS }),
        {
          id: 'multi-model-max',
          ttl: 3500,
        },
      );
    }
  }, []);

  const closePreview = useCallback((restoreFocus = false) => {
    setPreview(null);
    if (restoreFocus && isKeyboardModality()) {
      requestAnimationFrame(() => {
        if (trigger.current?.isConnected) trigger.current.focus({ preventScroll: true });
      });
    }
  }, []);

  const openPreview = useCallback(
    (target: PreviewTarget) => {
      if (target.kind === 'report') {
        setSelectedBatchTask(null);
        setSelectedReport({ workspaceId: activeId, reportId: target.reportId });
        setReadyCompletedReport((cur) => (cur?.reportId === target.reportId ? null : cur));
        setShowCommitReady(false);
        setShowRepoReady(false);
        setPreview(null);
        return;
      }
      trigger.current = document.activeElement as HTMLElement;
      setPreview((current) => {
        if (current && previewIdentity(current) === previewIdentity(target)) {
          // 报告中带行号的链接再次点击时，保持抽屉打开并重新居中高亮，避免误关闭。
          if ((target.kind === 'reportFile' || target.kind === 'snapshot') && target.line !== undefined) {
            const prevNonce =
              current.kind === 'reportFile' || current.kind === 'snapshot' ? (current.jumpNonce ?? 0) : 0;
            return { ...target, jumpNonce: prevNonce + 1 };
          }
          return null;
        }
        return target;
      });
    },
    [activeId],
  );

  const loadCommitFilesIfNeeded = useCallback((selection: CommitReviewSelection) => {
    const key = `${selection.repoId}:${selection.commitOid}`;
    if (commitFilesMapRef.current[key] || commitFilesInflightRef.current.has(key)) return;
    commitFilesInflightRef.current.add(key);
    void call(window.collate.git.commitFiles({ repoId: selection.repoId, commitOid: selection.commitOid }))
      .then((files) => setCommitFilesMap((curr) => ({ ...curr, [key]: files })))
      .catch(useApp.getState().setError)
      .finally(() => {
        commitFilesInflightRef.current.delete(key);
      });
  }, []);

  const loadRepoTree = useCallback(
    (repoId: string, source: 'working' | 'head', force = false, targetKind?: CodebaseTargetKind) => {
      const effectiveSource = targetKind === 'workspace' ? 'working' : source;
      const key = repoTreeKey(repoId, effectiveSource, targetKind);
      if (!force && (repoTreesRef.current[key] || repoTreeInflightRef.current.has(key))) return;
      if (force && repoTreeInflightRef.current.has(key)) return;
      repoTreeInflightRef.current.add(key);
      setRepoTreeLoading((prev) => (prev[key] ? prev : { ...prev, [key]: true }));
      void call(
        window.collate.repository.tree({
          repoId,
          source: effectiveSource,
          ...(targetKind ? { targetKind } : {}),
        }),
      )
        .then((tree) => setRepoTrees((prev) => ({ ...prev, [key]: tree })))
        .catch(useApp.getState().setError)
        .finally(() => {
          repoTreeInflightRef.current.delete(key);
          setRepoTreeLoading((prev) => {
            if (!prev[key]) return prev;
            const next = { ...prev };
            delete next[key];
            return next;
          });
        });
    },
    [],
  );

  const addReviewCommit = useCallback(
    (selection: CommitReviewSelection) => {
      const idx = reviewCommits.findIndex((item) => item.repoId === selection.repoId);
      const replaced = idx >= 0;
      const total = replaced ? reviewCommits.length : reviewCommits.length + 1;
      setReviewRepos([]);
      setShowRepoReady(false);
      setReviewCommits((prev) => {
        const pos = prev.findIndex((item) => item.repoId === selection.repoId);
        if (pos >= 0) {
          const next = [...prev];
          next[pos] = selection;
          return next;
        }
        return [...prev, selection];
      });
      loadCommitFilesIfNeeded(selection);
      if (running) {
        useApp.getState().notify(
          'info',
          i18n.t('workbench:workbench.commitAddedWhileRunning', {
            repo: selection.repoName,
            short: selection.commitOid.slice(0, 8),
          }),
        );
        return;
      }
      setShowCommitReady(true);
      setSelectedReport(null);
      setSelectedBatchTask(null);
      useApp.getState().notify(
        'info',
        replaced
          ? i18n.t('workbench:workbench.commitSwitchedToast', {
              repo: selection.repoName,
              short: selection.commitOid.slice(0, 8),
            })
          : i18n.t('workbench:workbench.commitAddedToast', {
              repo: selection.repoName,
              short: selection.commitOid.slice(0, 8),
              count: total,
            }),
      );
    },
    [reviewCommits, loadCommitFilesIfNeeded, running],
  );

  const removeReviewCommit = useCallback((repoId: string) => {
    setReviewCommits((prev) => {
      const next = prev.filter((item) => item.repoId !== repoId);
      if (next.length === 0) setShowCommitReady(false);
      return next;
    });
  }, []);

  const clearReviewCommits = useCallback(() => {
    // 审查运行期间不允许改目标：否则运行中的任务会被当前目标重新贴标签（提交审查显示成暂存审查）。
    if (running) return;
    setReviewCommits([]);
    setShowCommitReady(false);
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setRetainedReport(null);
  }, [running]);

  const addReviewRepo = useCallback(
    (repo: Repository) => {
      const exists = reviewRepos.some((item) => item.repoId === repo.id);
      const total = exists ? reviewRepos.length : reviewRepos.length + 1;
      setReviewCommits([]);
      setShowCommitReady(false);
      setReviewRepos((prev) =>
        prev.some((item) => item.repoId === repo.id)
          ? prev
          : [...prev, { repoId: repo.id, repoName: repo.displayName, paths: [] }],
      );
      loadRepoTree(repo.id, 'working');
      if (running) {
        useApp
          .getState()
          .notify('info', i18n.t('workbench:workbench.repoAddedWhileRunning', { repo: repo.displayName }));
        return;
      }
      setShowRepoReady(true);
      setSelectedReport(null);
      setSelectedBatchTask(null);
      if (!exists) {
        useApp
          .getState()
          .notify(
            'info',
            i18n.t('workbench:workbench.repoAddedToast', { repo: repo.displayName, count: total }),
          );
      }
    },
    [reviewRepos, loadRepoTree, running],
  );

  const removeReviewRepo = useCallback((repoId: string) => {
    setReviewRepos((prev) => {
      const next = prev.filter((item) => item.repoId !== repoId);
      if (next.length === 0) setShowRepoReady(false);
      return next;
    });
    setExpandedDirRepos((prev) => {
      if (!prev.has(repoId)) return prev;
      const next = new Set(prev);
      next.delete(repoId);
      return next;
    });
    setDirQueries((prev) => {
      if (!(repoId in prev)) return prev;
      const next = { ...prev };
      delete next[repoId];
      return next;
    });
  }, []);

  const clearReviewRepos = useCallback(() => {
    if (running) return;
    setReviewRepos([]);
    setShowRepoReady(false);
    setExpandedDirRepos(new Set());
    setDirQueries({});
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setReadyCompletedReport(null);
    setRetainedReport(null);
  }, [running]);

  const clearSettledBatch = useCallback(
    (workspaceId: string) => {
      if (!workspaceId) return;
      setSettledBatchByWorkspace((prev) => {
        const bid = prev[workspaceId];
        if (!bid) return prev;
        delete batchContextRef.current[bid];
        unmarkBatchSettled(bid);
        updateBatchTrackers((trackers) => {
          if (!trackers[bid]) return trackers;
          const next = { ...trackers };
          delete next[bid];
          return next;
        });
        const next = { ...prev };
        delete next[workspaceId];
        return next;
      });
      setSelectedBatchTask((curr) => (curr && curr.workspaceId === workspaceId ? null : curr));
      setFocusedBatchTaskId(null);
      useApp.getState().clearSessionFailure(workspaceId);
    },
    [updateBatchTrackers, unmarkBatchSettled],
  );

  /** 关闭当前报告并回到「准备审查暂存」页面（主动点击返回或回退提交后调用）。 */
  const returnToStagedReady = useCallback(() => {
    // 审查运行期间不切换视图：暂存变化只影响可写状态，不应把运行中的任务重新贴标签。
    if (running) return;
    const currentWorkspaceId = useApp.getState().activeId;
    if (currentWorkspaceId) {
      delete pendingSessionReportsRef.current[currentWorkspaceId];
      clearSettledBatch(currentWorkspaceId);
    }
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setReadyCompletedReport(null);
    setRetainedReport(null);
    setReviewCommits([]);
    setShowCommitReady(false);
    setReviewRepos([]);
    setShowRepoReady(false);
    setExpandedDirRepos(new Set());
    setDirQueries({});
  }, [running, clearSettledBatch]);

  /** 左侧暂存变动时仅收起旧的暂存审查报告，避免误清无关的仓库范围、目录过滤、提交选择与失败诊断。 */
  const handleStagingChanged = useCallback(() => {
    if (running || commitMode || repoMode || failure || selectedBatchTaskRef.current) return;
    if (report && (isCommitReport(report) || isCodebaseReport(report))) return;
    const currentWorkspaceId = useApp.getState().activeId;
    if (currentWorkspaceId) {
      delete pendingSessionReportsRef.current[currentWorkspaceId];
    }
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setReadyCompletedReport(null);
    setRetainedReport(null);
  }, [running, commitMode, repoMode, failure, report]);

  /** 关闭当前报告并返回工作台准备页（无 Git 时保留工作区范围回代码准备页；有 Git 且刚看完代码库报告且范围非空时回代码准备页，否则回暂存页）。 */
  const returnToWorkbenchReady = useCallback(() => {
    if (running) return;
    const currentWorkspaceId = useApp.getState().activeId;
    if (currentWorkspaceId) {
      delete pendingSessionReportsRef.current[currentWorkspaceId];
      clearSettledBatch(currentWorkspaceId);
    }
    const stayInCodebase =
      !knownHasGitRepos || Boolean(report && isCodebaseReport(report) && reviewRepos.length > 0);
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setReadyCompletedReport(null);
    setRetainedReport(null);
    setReviewCommits([]);
    setShowCommitReady(false);
    if (stayInCodebase) {
      if (reviewRepos.length > 0) {
        for (const item of reviewRepos) {
          loadRepoTree(item.repoId, 'working', false, item.targetKind);
        }
        setShowRepoReady(true);
      } else {
        setShowRepoReady(false);
      }
      return;
    }
    setReviewRepos([]);
    setShowRepoReady(false);
    setExpandedDirRepos(new Set());
    setDirQueries({});
  }, [running, clearSettledBatch, knownHasGitRepos, report, reviewRepos, loadRepoTree]);

  const enterRepoReady = useCallback(() => {
    if (!effectiveRepos.length) return;
    setReviewCommits([]);
    setShowCommitReady(false);
    const next: CodebaseReviewSelection[] = reviewRepos.length
      ? reviewRepos
      : effectiveRepos.map((repo) => ({ repoId: repo.id, repoName: repo.displayName, paths: [] }));
    if (!reviewRepos.length) setReviewRepos(next);
    for (const item of next) loadRepoTree(item.repoId, 'working', false, item.targetKind);
    setShowRepoReady(true);
    setSelectedReport(null);
    setSelectedBatchTask(null);
  }, [effectiveRepos, reviewRepos, loadRepoTree]);

  const addAllReposToReview = useCallback(() => {
    const existing = new Set(reviewRepos.map((item) => item.repoId));
    const added = effectiveRepos
      .filter((repo) => !existing.has(repo.id))
      .map((repo) => ({ repoId: repo.id, repoName: repo.displayName, paths: [] }));
    if (!added.length) return;
    setReviewRepos((prev) => {
      const seen = new Set(prev.map((item) => item.repoId));
      const fresh = added.filter((item) => !seen.has(item.repoId));
      return fresh.length ? [...prev, ...fresh] : prev;
    });
    for (const item of added) loadRepoTree(item.repoId, 'working');
  }, [effectiveRepos, reviewRepos, loadRepoTree]);

  const addScopeTargetsToReview = useCallback(
    (targets: ExplorerScopeTarget[], options?: { replace?: boolean }): boolean => {
      if (targets.length === 0) return false;
      const replace = Boolean(options?.replace);
      const nextScope = replace
        ? replaceScopeTargets(targets, platform)
        : addScopeTargets(reviewRepos, targets, platform);
      const overflow = findScopeOverflowRepo(nextScope, MAX_SCOPE_PATHS_PER_REPO);
      if (overflow) {
        useApp.getState().notify(
          'warning',
          i18n.t('workbench:explorer.scopeLimitExceeded', {
            repo: overflow.repoName,
            limit: MAX_SCOPE_PATHS_PER_REPO,
          }),
        );
        return false;
      }
      const affectedIds = new Set(targets.map((item) => item.repoId));
      setReviewCommits([]);
      setShowCommitReady(false);
      setReviewRepos(nextScope);
      for (const item of nextScope) {
        if (affectedIds.has(item.repoId)) {
          loadRepoTree(item.repoId, 'working', false, item.targetKind);
        }
      }
      if (running) {
        useApp
          .getState()
          .notify('info', i18n.t('workbench:explorer.scopeUpdatedWhileRunning', { count: targets.length }));
        return true;
      }
      if (activeId) useApp.getState().clearSessionFailure(activeId);
      setShowRepoReady(true);
      setSelectedReport(null);
      setSelectedBatchTask(null);
      useApp
        .getState()
        .notify(
          'info',
          replace
            ? i18n.t('workbench:explorer.scopeReplacedToast', { count: targets.length })
            : i18n.t('workbench:explorer.scopeAddedToast', { count: targets.length }),
        );
      return true;
    },
    [reviewRepos, loadRepoTree, running, platform, activeId],
  );

  const addWholeWorkspaceToReview = useCallback(() => {
    if (!activeId || !activeWorkspace) return;
    addScopeTargetsToReview([
      {
        repoId: activeId,
        repoName: activeWorkspace.displayName,
        targetKind: 'workspace',
        path: '',
        kind: 'repo',
      },
    ]);
  }, [activeId, activeWorkspace, addScopeTargetsToReview]);

  const removeScopeTargetsFromReview = useCallback(
    (targets: ExplorerScopeTarget[]) => {
      if (targets.length === 0) return;
      const next = removeScopeTargets(reviewRepos, targets, platform);
      const remainingIds = new Set(next.map((item) => item.repoId));
      const removedIds = reviewRepos.map((item) => item.repoId).filter((id) => !remainingIds.has(id));
      setReviewRepos(next);
      if (next.length === 0) setShowRepoReady(false);
      if (removedIds.length > 0) {
        setExpandedDirRepos((prev) => {
          let changed = false;
          const updated = new Set(prev);
          for (const id of removedIds) {
            if (updated.delete(id)) changed = true;
          }
          return changed ? updated : prev;
        });
        setDirQueries((prev) => {
          let changed = false;
          const updated = { ...prev };
          for (const id of removedIds) {
            if (id in updated) {
              delete updated[id];
              changed = true;
            }
          }
          return changed ? updated : prev;
        });
      }
    },
    [reviewRepos, platform],
  );

  const openScopeReadyFromExplorer = useCallback(() => {
    if (!reviewRepos.length || running) return;
    setReviewCommits([]);
    setShowCommitReady(false);
    for (const item of reviewRepos) {
      loadRepoTree(item.repoId, 'working', false, item.targetKind);
    }
    if (activeId) useApp.getState().clearSessionFailure(activeId);
    setShowRepoReady(true);
    setSelectedReport(null);
    setSelectedBatchTask(null);
  }, [reviewRepos, running, loadRepoTree, activeId]);

  const openFilesSidebar = useCallback(() => {
    useApp.getState().setUi({ sidebar: 'files', collapsed: false });
  }, []);

  const toggleRepoDirFilter = useCallback(
    (repoId: string, dir: string) => {
      setReviewRepos((prev) =>
        prev.map((item) => {
          if (item.repoId !== repoId) return item;
          const nextPaths = toggleDirectoryPrefix(item.paths, dir, platform);
          const nextKinds: Record<string, 'file' | 'dir'> = {};
          for (const p of nextPaths) {
            nextKinds[p] = item.pathKinds?.[p] ?? 'dir';
          }
          return { ...item, paths: nextPaths, pathKinds: nextKinds };
        }),
      );
    },
    [platform],
  );

  const clearRepoDirFilter = useCallback((repoId: string) => {
    setReviewRepos((prev) =>
      prev.map((item) => (item.repoId === repoId ? { ...item, paths: [], pathKinds: {} } : item)),
    );
  }, []);

  const toggleExpandRepoDirs = useCallback(
    (repoId: string, targetKind?: CodebaseTargetKind) => {
      const expanding = !expandedDirReposRef.current.has(repoId);
      setExpandedDirRepos((prev) => {
        const next = new Set(prev);
        if (next.has(repoId)) next.delete(repoId);
        else next.add(repoId);
        return next;
      });
      if (expanding) {
        loadRepoTree(repoId, 'working', false, targetKind);
      }
    },
    [loadRepoTree],
  );

  function deleteReports(reportIds: string[]) {
    const dropped = new Set(reportIds);
    for (const [workspaceId, pendingId] of Object.entries(pendingSessionReportsRef.current)) {
      if (dropped.has(pendingId)) delete pendingSessionReportsRef.current[workspaceId];
    }
    const storeForToast = useApp.getState();
    reviewToastsRef.current = reviewToastsRef.current.filter((entry) => {
      if (entry.reportIds.some((id) => dropped.has(id))) {
        storeForToast.dismissToast(entry.toastId);
        return false;
      }
      return true;
    });
    setSelectedReport((selected) => (selected && dropped.has(selected.reportId) ? null : selected));
    setReadyCompletedReport((ready) => (ready && dropped.has(ready.reportId) ? null : ready));
    updateBatchTrackers((prev) => pruneDeletedBatchReports(prev, dropped));
    for (const id of dropped) reportScrollTopRef.current.delete(id);
    setRetainedReport((loaded) => {
      if (!loaded) return null;
      if (dropped.has(loaded.id)) return null;
      if (loaded.batchReports?.some((ref) => dropped.has(ref.id))) {
        const remaining = loaded.batchReports.filter((ref) => !dropped.has(ref.id));
        return {
          ...loaded,
          batchReports: remaining.length > 1 ? remaining : undefined,
        };
      }
      return loaded;
    });
    useApp.setState((s) => {
      const nextReports = { ...s.reports };
      for (const id of dropped) delete nextReports[id];
      for (const [key, cached] of Object.entries(nextReports)) {
        if (cached.batchReports?.some((ref) => dropped.has(ref.id))) {
          const remaining = cached.batchReports.filter((ref) => !dropped.has(ref.id));
          nextReports[key] = {
            ...cached,
            batchReports: remaining.length > 1 ? remaining : undefined,
          };
        }
      }
      return {
        reports: nextReports,
        tasks: Object.fromEntries(
          Object.entries(s.tasks).map(([workspaceId, items]) => [
            workspaceId,
            items.map((item) => {
              const dropReport = Boolean(item.reportId && dropped.has(item.reportId));
              const dropShared = Boolean(item.sharedReportId && dropped.has(item.sharedReportId));
              return dropReport || dropShared
                ? {
                    ...item,
                    ...(dropReport ? { reportId: null } : {}),
                    ...(dropShared ? { sharedReportId: null } : {}),
                  }
                : item;
            }),
          ]),
        ),
      };
    });
    const store = useApp.getState();
    void store.refresh().catch(store.setError);
    store.notify(
      'success',
      reportIds.length > 1
        ? i18n.t('workbench:reportList.deletedBatchToast', { count: reportIds.length })
        : i18n.t('workbench:reportList.deletedSingleToast'),
    );
  }
  function deleteReport(reportId: string) {
    deleteReports([reportId]);
  }

  useEffect(() => {
    syncDocumentAppearance(theme, accent);
  }, [theme, accent]);

  useEffect(() => {
    const store = useApp.getState();
    if (!closing) {
      store.dismissToast('closing');
      return;
    }
    store.notify('warning', i18n.t('workbench:workbench.closingMessage'), {
      id: 'closing',
      title: i18n.t('workbench:workbench.closingTitle'),
      ttl: 0,
      action: {
        label: i18n.t('workbench:workbench.keepOpen'),
        run: () => void call(window.collate.app.keepOpen({})).catch(store.setError),
      },
    });
  }, [closing]);

  useEffect(() => {
    const store = useApp.getState();
    for (const entry of reviewToastsRef.current) {
      if (entry.workspaceId !== activeId) store.dismissToast(entry.toastId);
    }
    reviewToastsRef.current = reviewToastsRef.current.filter((entry) => entry.workspaceId === activeId);
    const pendingReportId = activeId ? pendingSessionReportsRef.current[activeId] : undefined;
    if (pendingReportId && activeId) delete pendingSessionReportsRef.current[activeId];
    setPreview(null);
    setRetainedReport(null);
    reportScrollTopRef.current.clear();
    setReadyCompletedReport(null);
    setFocusedBatchTaskId(null);
    setSelectedBatchTask(null);
    setSelectedReport(
      pendingReportId && activeId ? { workspaceId: activeId, reportId: pendingReportId } : null,
    );
    setQuery('');
    setExplorerQuery('');
    setExplorerHasExpanded(false);
    setReviewCommits([]);
    setCommitFilesMap({});
    setShowCommitReady(false);
    setReviewRepos([]);
    setShowRepoReady(false);
    setRepoTrees({});
    setRepoTreeLoading({});
    setExpandedDirRepos(new Set());
    setDirQueries({});
    resetSeqRef.current++;
    resetBusyRef.current = false;
    setResetBusy(false);
    setResetTarget(null);
    setPushFailQueue([]);
    setPushModalBusy(null);
    setPushModalError(null);
    pushRetrySeqRef.current++;
    panelRefreshSeqRef.current++;
    setPanelRefreshing(false);
  }, [activeId]);

  const applySessionReviewCompleted = useCallback(
    (completed: SelectedReportRef, showDefaultToast: boolean) => {
      const decision = resolveCompletionSwitch({
        completed,
        activeWorkspaceId: useApp.getState().activeId,
        currentSelectedReport: selectedReportRef.current,
        hasActiveDiffPreview: Boolean(previewRef.current),
      });
      if (decision.kind === 'defer_workspace') {
        pendingSessionReportsRef.current[decision.workspaceId] = decision.reportId;
        if (showDefaultToast) {
          useApp.getState().notify('success', i18n.t('workbench:workbench.reviewCompletedToast'));
        }
        return;
      }
      if (decision.kind === 'banner') {
        const toastId = `review-ready:${decision.reportId}`;
        reviewToastsRef.current = [
          ...reviewToastsRef.current.filter((entry) => entry.toastId !== toastId),
          { toastId, workspaceId: completed.workspaceId, reportIds: [decision.reportId] },
        ];
        setReadyCompletedReport({ workspaceId: completed.workspaceId, reportId: decision.reportId });
        useApp.getState().notify('success', i18n.t('workbench:workbench.reviewCompletedReadyBanner'), {
          id: toastId,
          ttl: 8000,
          action: {
            label: i18n.t('workbench:workbench.viewNewReport'),
            run: () => {
              if (useApp.getState().activeId !== completed.workspaceId) return;
              setReadyCompletedReport(null);
              setSelectedBatchTask(null);
              setPreview(null);
              setSelectedReport({ workspaceId: completed.workspaceId, reportId: decision.reportId });
            },
          },
        });
        return;
      }
      if (
        selectedReportRef.current?.workspaceId === completed.workspaceId &&
        selectedReportRef.current?.reportId === decision.reportId
      ) {
        return;
      }
      setReadyCompletedReport(null);
      setSelectedBatchTask(null);
      setPreview(null);
      setSelectedReport({ workspaceId: completed.workspaceId, reportId: decision.reportId });
      if (decision.previousReportId) {
        const prevReportId = decision.previousReportId;
        const toastId = `review-switched:${decision.reportId}`;
        reviewToastsRef.current = [
          ...reviewToastsRef.current.filter((entry) => entry.toastId !== toastId),
          { toastId, workspaceId: completed.workspaceId, reportIds: [decision.reportId, prevReportId] },
        ];
        useApp.getState().notify('success', i18n.t('workbench:workbench.reviewCompletedAutoSwitched'), {
          id: toastId,
          ttl: 7000,
          action: {
            label: i18n.t('workbench:workbench.returnToPreviousReport'),
            run: () => {
              if (useApp.getState().activeId !== completed.workspaceId) return;
              setSelectedBatchTask(null);
              setPreview(null);
              setSelectedReport({ workspaceId: completed.workspaceId, reportId: prevReportId });
            },
          },
        });
      } else if (showDefaultToast) {
        useApp.getState().notify('success', i18n.t('workbench:workbench.reviewCompletedToast'));
      }
    },
    [],
  );

  const handleSessionReviewSettled = useCallback(
    (item: Task, showToast: boolean) => {
      const workspaceId = item.workspaceId;
      const batchId = item.batchId ?? null;
      if (!batchId) {
        if (item.state === 'completed' && item.reportId) {
          applySessionReviewCompleted({ workspaceId, reportId: item.reportId }, showToast);
        }
        return;
      }

      const wsTasks = useApp.getState().tasks[workspaceId] ?? [];
      const wasAlreadySettled = settledBatchIdsRef.current.has(batchId);
      const existingTracker =
        batchTrackersRef.current[batchId] ??
        createSessionBatchTracker(
          batchId,
          workspaceId,
          wsTasks.filter((t) => t.batchId === batchId),
        );
      const outcome = settleSessionBatchTask({
        batch: existingTracker,
        item,
        workspaceTasks: wsTasks,
        focusedTaskId: focusedBatchTaskIdRef.current,
      });

      if (outcome.invalidateReportIds.length > 0 && item.state === 'completed' && item.reportId) {
        useApp.setState((s) => {
          let changed = false;
          const nextReports = { ...s.reports };
          for (const siblingId of outcome.invalidateReportIds) {
            if (nextReports[siblingId]) {
              delete nextReports[siblingId];
              changed = true;
            }
          }
          return changed ? { reports: nextReports } : s;
        });
        setReportCacheBump((n) => n + 1);
        setReportRefreshToken((n) => n + 1);
      }

      if (wasAlreadySettled) {
        if (outcome.kind === 'running' || outcome.retainBatch) {
          updateBatchTrackers((prev) => ({ ...prev, [batchId]: outcome.nextBatch }));
        } else {
          delete batchContextRef.current[batchId];
          unmarkBatchSettled(batchId);
          updateBatchTrackers((prev) => {
            if (!prev[batchId]) return prev;
            const next = { ...prev };
            delete next[batchId];
            return next;
          });
        }

        const viewingThisTask =
          selectedBatchTaskRef.current?.workspaceId === workspaceId &&
          selectedBatchTaskRef.current?.taskId === item.taskId;
        const viewingSameBatchReport = Boolean(
          selectedReportRef.current &&
          selectedReportRef.current.workspaceId === workspaceId &&
          outcome.invalidateReportIds.includes(selectedReportRef.current.reportId),
        );

        if (item.state === 'completed' && item.reportId) {
          setSettledBatchByWorkspace((prev) => {
            if (prev[workspaceId] !== batchId) return prev;
            const next = { ...prev };
            delete next[workspaceId];
            return next;
          });
          if (viewingThisTask) {
            setSelectedBatchTask(null);
            setPreview(null);
            setSelectedReport({ workspaceId, reportId: item.reportId });
            if (showToast && useApp.getState().activeId === workspaceId) {
              useApp.getState().notify(
                'success',
                i18n.t('workbench:workbench.batchModelCompletedToast', {
                  model: item.model || '',
                }),
              );
            }
          } else if (viewingSameBatchReport) {
            if (showToast && useApp.getState().activeId === workspaceId) {
              useApp.getState().notify(
                'success',
                i18n.t('workbench:workbench.batchModelCompletedToast', {
                  model: item.model || '',
                }),
              );
            }
          } else {
            applySessionReviewCompleted({ workspaceId, reportId: item.reportId }, showToast);
          }
        } else if (outcome.kind === 'settled' && !outcome.retainBatch) {
          if (viewingThisTask) setSelectedBatchTask(null);
          setSettledBatchByWorkspace((prev) => {
            if (prev[workspaceId] !== batchId) return prev;
            const next = { ...prev };
            delete next[workspaceId];
            return next;
          });
        }
        return;
      }

      if (outcome.kind === 'running') {
        updateBatchTrackers((prev) => ({ ...prev, [batchId]: outcome.nextBatch }));
        if (outcome.completedReportId && showToast && useApp.getState().activeId === workspaceId) {
          useApp.getState().notify(
            'success',
            i18n.t('workbench:workbench.batchModelCompletedToast', {
              model: item.model || '',
            }),
          );
        }
        return;
      }

      markBatchSettled(batchId);
      if (outcome.retainBatch) {
        updateBatchTrackers((prev) => ({ ...prev, [batchId]: outcome.nextBatch }));
      } else {
        delete batchContextRef.current[batchId];
        unmarkBatchSettled(batchId);
        updateBatchTrackers((prev) => {
          if (!prev[batchId]) return prev;
          const next = { ...prev };
          delete next[batchId];
          return next;
        });
      }

      if (outcome.targetReportId && outcome.completedCount > 0) {
        setSettledBatchByWorkspace((prev) => {
          if (prev[workspaceId] !== batchId) return prev;
          const next = { ...prev };
          delete next[workspaceId];
          return next;
        });
        const keepFocusedInterruptedTask =
          outcome.retainBatch &&
          item.state !== 'completed' &&
          focusedBatchTaskIdRef.current === item.taskId &&
          useApp.getState().activeId === workspaceId;
        setFocusedBatchTaskId(null);
        useApp.getState().clearSessionFailure(workspaceId);
        if (keepFocusedInterruptedTask) {
          setSelectedReport(null);
          setSelectedBatchTask({ workspaceId, batchId, taskId: item.taskId });
        } else {
          setSelectedBatchTask(null);
          applySessionReviewCompleted({ workspaceId, reportId: outcome.targetReportId }, false);
          if (showToast || outcome.completedCount > 1) {
            useApp
              .getState()
              .notify(
                'success',
                outcome.completedCount > 1
                  ? i18n.t('workbench:workbench.batchAllCompletedToast', { count: outcome.completedCount })
                  : i18n.t('workbench:workbench.reviewCompletedToast'),
              );
          }
        }
      } else if (outcome.retainBatch) {
        // 整批 0 报告但存在失败或可继续模型：落入顶栏多模型 Tab 视图展示各路错误/停止详情与继续入口。
        useApp.getState().clearSessionFailure(workspaceId);
        setSettledBatchByWorkspace((prev) => ({ ...prev, [workspaceId]: batchId }));
        setFocusedBatchTaskId(null);
        setSelectedReport(null);
        const firstTarget =
          outcome.incompleteTasks.find((t) => t.state === 'failed') ?? outcome.incompleteTasks[0];
        if (firstTarget) {
          setSelectedBatchTask({ workspaceId, batchId, taskId: firstTarget.taskId });
        }
      } else {
        setSettledBatchByWorkspace((prev) => {
          if (prev[workspaceId] !== batchId) return prev;
          const next = { ...prev };
          delete next[workspaceId];
          return next;
        });
        setFocusedBatchTaskId(null);
        setSelectedBatchTask(null);
      }
    },
    [applySessionReviewCompleted, updateBatchTrackers, markBatchSettled, unmarkBatchSettled],
  );

  // 监测本会话主动发起的审查任务（同时覆盖 review.updated 推送与定时 refresh 轮询，消除竞态）。
  useEffect(() => {
    if (sessionReviewTasksRef.current.size === 0 || tasks.length === 0) return;
    const { settled, nextPending } = consumeSettledSessionTasks(sessionReviewTasksRef.current, tasks);
    sessionReviewTasksRef.current = nextPending;
    for (const item of settled) {
      handleSessionReviewSettled(item, true);
    }
  }, [tasks, activeId, handleSessionReviewSettled]);

  // 在真正切到新报告的当帧绘制前同步恢复该报告上次阅读位置，避免旧报告先弹回顶部再跳变的视觉错拍。
  useLayoutEffect(() => {
    const nextId = report?.id ?? null;
    activeRenderedReportIdRef.current = nextId;
    if (!nextId) {
      reportScrollTopRef.current.clear();
      return;
    }
    const scroller = centerScroll.current;
    if (scroller) {
      scroller.scrollTop = reportScrollTopRef.current.get(nextId) ?? 0;
    }
  }, [report?.id]);

  useEffect(() => {
    if (reportId) fetchReportToCache(reportId, true);
  }, [reportId, activeId, reportCacheBump, fetchReportToCache]);

  useEffect(() => {
    if (!initialized.current) {
      initialized.current = true;
      void useApp.getState().init();
    }
    let disposed = false,
      busy = false,
      warned = false,
      lastSeq = 0,
      lastSession = '',
      pollDelayMs = POLL_BASE_MS,
      lastFullRefreshAt = Date.now(),
      windowFocused = typeof document === 'undefined' ? true : document.hasFocus(),
      timer: ReturnType<typeof setTimeout> | undefined;

    const clearPollTimer = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
    const schedulePoll = (delay: number) => {
      clearPollTimer();
      // 非聚焦后台窗口暂停周期轮询，避免多窗口同时争抢 Core 串行锁；重新聚焦时立即补刷。
      if (disposed || document.hidden || !windowFocused) return;
      timer = setTimeout(() => {
        timer = undefined;
        if (disposed || document.hidden || !windowFocused) return;
        runRefresh('poll');
      }, delay);
    };
    const runRefresh = (source: 'poll' | 'event' | 'resume' | 'review_done') => {
      const store = useApp.getState();
      if (!store.activeId) {
        if (source === 'poll') schedulePoll(POLL_BASE_MS);
        return;
      }
      if (busy) {
        if (source === 'poll') schedulePoll(pollDelayMs);
        return;
      }
      const reviewActive = hasActiveReviewTask(store.tasks, store.activeId);
      // 审查运行期间降频到 30s 再做整块每仓拉取（git.status + getDraft + operations.list），
      // 中途仅在事件漏推/切回前台时做轻量 tasks 兜底，避免抢占 core 串行队列。
      const skipRepoDetails =
        reviewActive && source !== 'review_done' && Date.now() - lastFullRefreshAt < POLL_REVIEW_MS;
      const beforeSig = skipRepoDetails
        ? ''
        : workspaceStatusSignature(
            store.repositories.map((r) => r.id),
            store.statuses,
          );
      busy = true;
      void store
        .refresh(undefined, skipRepoDetails ? { skipRepoDetails: true } : undefined)
        .then(() => {
          warned = false;
          if (!skipRepoDetails) lastFullRefreshAt = Date.now();
          const nextState = useApp.getState();
          const nextReviewActive = hasActiveReviewTask(nextState.tasks, nextState.activeId);
          if (source === 'event' || source === 'resume' || source === 'review_done') {
            pollDelayMs = nextReviewActive ? POLL_REVIEW_MS : POLL_BASE_MS;
          } else if (skipRepoDetails) {
            pollDelayMs = nextReviewActive ? POLL_REVIEW_MS : POLL_BASE_MS;
          } else {
            const afterSig = workspaceStatusSignature(
              nextState.repositories.map((r) => r.id),
              nextState.statuses,
            );
            pollDelayMs = nextPollDelayMs({
              currentMs: pollDelayMs,
              changed: afterSig !== beforeSig,
              reviewActive: nextReviewActive,
            });
          }
        })
        .catch((error) => {
          pollDelayMs = nextPollDelayMs({
            currentMs: pollDelayMs,
            changed: false,
            reviewActive: hasActiveReviewTask(useApp.getState().tasks, useApp.getState().activeId),
          });
          if (!warned) {
            warned = true;
            useApp.getState().setError(error);
          }
        })
        .finally(() => {
          busy = false;
          schedulePoll(pollDelayMs);
        });
    };

    schedulePoll(POLL_BASE_MS);
    const onVisibilityOrFocus = () => {
      if (document.hidden) {
        clearPollTimer();
        return;
      }
      windowFocused = true;
      pollDelayMs = POLL_BASE_MS;
      runRefresh('resume');
    };
    const onBlur = () => {
      windowFocused = false;
      clearPollTimer();
    };
    document.addEventListener('visibilitychange', onVisibilityOrFocus);
    window.addEventListener('focus', onVisibilityOrFocus);
    window.addEventListener('blur', onBlur);

    const off = window.collate.onEvent((event) => {
      if (lastSession && (event.sessionId !== lastSession || event.seq !== lastSeq + 1)) {
        runRefresh('event');
      }
      lastSession = event.sessionId;
      lastSeq = event.seq;
      if (event.topic === 'review.updated') {
        const updated = event.task;
        const workspaceId = updated.workspaceId || event.workspaceId;
        if (workspaceId) {
          const store = useApp.getState();
          const isCurrentWorkspace = store.activeId === workspaceId;
          const previous = store.tasks[workspaceId]?.find(
            (item) =>
              item.taskId === updated.taskId || (updated.reviewId && item.taskId === updated.reviewId),
          );
          const wasReviewActive = hasActiveReviewTask(store.tasks, store.activeId);
          useApp.setState((s) => ({
            tasks: {
              ...s.tasks,
              [workspaceId]: [
                updated,
                ...(s.tasks[workspaceId] ?? []).filter(
                  (t) => t.taskId !== updated.taskId && t.taskId !== updated.reviewId,
                ),
              ],
            },
            sessionFailures: updated.batchId
              ? s.sessionFailures
              : nextSessionFailures(s.sessionFailures, workspaceId, updated),
          }));
          const nowReviewActive = hasActiveReviewTask(useApp.getState().tasks, useApp.getState().activeId);
          if (updated.batchId && batchTrackersRef.current[updated.batchId]) {
            const bid = updated.batchId;
            const prevTracker = batchTrackersRef.current[bid];
            const prevSnap = prevTracker.tasksById[updated.taskId];
            const nextTracker = syncBatchTrackerTasks(prevTracker, [{ ...updated, workspaceId }]);
            if (nextTracker !== prevTracker) {
              batchTrackersRef.current = { ...batchTrackersRef.current, [bid]: nextTracker };
              const nextSnap = nextTracker.tasksById[updated.taskId];
              const metaChanged =
                prevSnap?.state !== updated.state ||
                prevSnap?.reportId !== updated.reportId ||
                prevSnap?.sharedReportId !== nextSnap?.sharedReportId ||
                prevSnap?.error !== updated.error ||
                prevSnap?.elapsedMs !== updated.elapsedMs ||
                prevSnap?.resumable !== updated.resumable ||
                (updated.snapshotIds?.length ?? 0) !== (prevSnap?.snapshotIds?.length ?? 0);
              if (metaChanged) {
                setBatchTrackers(batchTrackersRef.current);
              }
            }
          }
          if (wasReviewActive && !nowReviewActive) {
            // 审查结束后立刻补刷一次完整仓库状态并恢复 4s 轮询。
            pollDelayMs = POLL_BASE_MS;
            runRefresh('review_done');
          }
          const matchedSessionId = sessionReviewTasksRef.current.has(updated.taskId)
            ? updated.taskId
            : updated.reviewId && sessionReviewTasksRef.current.has(updated.reviewId)
              ? updated.reviewId
              : null;
          if (updated.state === 'failed' && previous?.state !== 'failed' && isCurrentWorkspace)
            useApp
              .getState()
              .notify(
                'error',
                updated.error
                  ? formatAppError(updated.error, i18n.t)
                  : i18n.t('workbench:workbench.reviewFailedToast'),
                updated.batchId && updated.model ? { title: updated.model } : undefined,
              );
          if (matchedSessionId) {
            if (
              updated.state === 'completed' ||
              updated.state === 'failed' ||
              updated.state === 'cancelled'
            ) {
              sessionReviewTasksRef.current.delete(matchedSessionId);
              handleSessionReviewSettled(
                { ...updated, workspaceId },
                updated.state === 'completed' ? previous?.state !== 'completed' : false,
              );
            }
          } else if (updated.state === 'completed' && previous?.state !== 'completed') {
            setReportRefreshToken((n) => n + 1);
            if (isCurrentWorkspace) {
              useApp.getState().notify('success', i18n.t('workbench:workbench.reviewCompletedToast'));
            }
          }
        }
      }
      if (event.topic === 'message.stream') {
        if (!event.workspaceId || event.workspaceId === useApp.getState().activeId) {
          useApp.getState().applyMessageStream(event.messageStream);
        }
      }
      if (event.topic === 'repository.invalidated') {
        if (!event.workspaceId || event.workspaceId === useApp.getState().activeId) {
          runRefresh('event');
          setFilesRefreshToken((n) => n + 1);
          setReportRefreshToken((n) => n + 1);
          void useApp
            .getState()
            .syncWorkspaces()
            .catch(() => {});
          void useApp
            .getState()
            .syncTrustedRepos()
            .catch(() => {});
        }
      }
      if (event.topic === 'settings.changed') {
        useApp.getState().applySettingsChanged(event.key, event.value);
      }
      if (event.topic === 'profiles.changed') {
        void useApp.getState().syncProfiles().catch(useApp.getState().setError);
      }
      if (event.topic === 'skills.changed') {
        void useApp.getState().syncSkills().catch(useApp.getState().setError);
      }
      if (event.topic === 'workspaces.changed') {
        void useApp.getState().syncWorkspaces().catch(useApp.getState().setError);
      }
      if (event.topic === 'windows.workspacesChanged') {
        useApp.getState().setOpenedWorkspaces(event.opened ?? {});
      }
      if (event.topic === 'app.closing') {
        useApp.setState({ closing: Boolean(event.closing) });
        if (event.error) useApp.getState().setError(event.error);
      }
      if (event.topic === 'window.state') {
        setMaximized(Boolean(event.maximized));
        setFullScreen(Boolean(event.fullScreen));
      }
      if (event.topic === 'app.flushDrafts') {
        const id = event.requestId;
        void useApp
          .getState()
          .persist()
          .then(() => call(window.collate.app.flushComplete({ id, ok: true })))
          .catch(async (error) => {
            useApp.getState().setError(error);
            await window.collate.app.flushComplete({ id, ok: false });
          });
      }
    });
    void window.collate.window.state({}).then((result) => {
      if (result.ok) {
        setMaximized(result.result.maximized);
        setFullScreen(result.result.fullScreen);
      }
    });
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !document.querySelector('dialog[open]')) {
        closePreview(true);
      }
    };
    document.addEventListener('keydown', escape);
    return () => {
      disposed = true;
      clearPollTimer();
      off();
      document.removeEventListener('visibilitychange', onVisibilityOrFocus);
      window.removeEventListener('focus', onVisibilityOrFocus);
      window.removeEventListener('blur', onBlur);
      document.removeEventListener('keydown', escape);
    };
  }, []);

  function buildReviewRepositories(): ParamsMap['reviews.start']['repositories'] {
    return commitMode
      ? reviewCommits.map((c) => ({ repoId: c.repoId, commitOid: c.commitOid }))
      : repoMode
        ? reviewRepos.map((r) => ({
            repoId: r.repoId,
            source: 'working',
            ...(r.targetKind ? { targetKind: r.targetKind } : {}),
            ...(r.paths.length ? { paths: r.paths } : {}),
          }))
        : repos.map((r) => ({ repoId: r.id }));
  }

  async function startReview() {
    const store = useApp.getState();
    if (running || store.busy.reviewStart || store.closing) return;
    if (commitMode) {
      if (!reviewCommits.length) return;
    } else if (repoMode) {
      if (!reviewRepos.length) return;
    } else if (!repos.length) {
      return;
    }
    const reviewRepositories = buildReviewRepositories();
    setSelectedReport(null);
    setSelectedBatchTask(null);
    setReadyCompletedReport(null);
    clearSettledBatch(store.activeId);
    store.clearSessionFailure(store.activeId);
    store.setBusy('reviewStart', true);
    try {
      if (isMultiModel) {
        const createdList = await call(
          window.collate.reviews.startBatch({
            workspaceId: store.activeId,
            targets: activeSelections,
            ...(selectedSkill ? { skillId: selectedSkill.id } : {}),
            intent: '',
            repositories: reviewRepositories,
          }),
        );
        setShowCommitReady(false);
        setShowRepoReady(false);
        const batchId = createdList[0]?.batchId ?? null;
        const createdIds = new Set(createdList.map((item) => item.taskId));
        for (const item of createdList) {
          sessionReviewTasksRef.current.add(item.taskId);
        }
        if (batchId) {
          batchContextRef.current[batchId] = {
            workspaceId: store.activeId,
            repositories: reviewRepositories,
            skillId: selectedSkill?.id,
            intent: '',
          };
          const tracker = createSessionBatchTracker(batchId, store.activeId, createdList);
          updateBatchTrackers((prev) => ({ ...prev, [batchId]: tracker }));
          unmarkBatchSettled(batchId);
          setFocusedBatchTaskId(createdList[0]?.taskId ?? null);
        }
        useApp.setState((s) => ({
          tasks: {
            ...s.tasks,
            [store.activeId]: [
              ...createdList,
              ...(s.tasks[store.activeId] ?? []).filter((t) => !createdIds.has(t.taskId)),
            ],
          },
        }));
        return;
      }
      const created = await call(
        window.collate.reviews.start({
          workspaceId: store.activeId,
          profileId: store.profileId,
          ...(activeModel ? { model: activeModel } : {}),
          ...(selectedSkill ? { skillId: selectedSkill.id } : {}),
          intent: '',
          repositories: reviewRepositories,
        }),
      );
      setShowCommitReady(false);
      setShowRepoReady(false);
      sessionReviewTasksRef.current.add(created.taskId);
      useApp.setState((s) => ({
        tasks: {
          ...s.tasks,
          [created.workspaceId]: [
            created,
            ...(s.tasks[created.workspaceId] ?? []).filter((t) => t.taskId !== created.taskId),
          ],
        },
      }));
    } catch (e) {
      store.setError(e);
    } finally {
      store.setBusy('reviewStart', false);
    }
  }

  async function cancelAllBatchReviews() {
    const targets = displayBatchTasks.filter(
      (item) => ACTIVE_REVIEW_STATES.includes(item.state) && item.state !== 'cancel_requested',
    );
    if (!targets.length) return;
    await Promise.all(
      targets.map((item) =>
        call(window.collate.reviews.cancel({ taskId: item.taskId })).catch(useApp.getState().setError),
      ),
    );
  }

  async function resumeTask(targetTask: Task) {
    const store = useApp.getState();
    if (!targetTask.resumable || resumingTaskIdsRef.current.has(targetTask.taskId) || store.closing) {
      return;
    }
    resumingTaskIdsRef.current.add(targetTask.taskId);
    setResumingTaskIds((prev) => {
      const next = new Set(prev);
      next.add(targetTask.taskId);
      return next;
    });
    try {
      const resumed = await call(window.collate.reviews.resume({ taskId: targetTask.taskId }));
      sessionReviewTasksRef.current.add(resumed.taskId);
      runningStartedAtMapRef.current.set(
        resumed.taskId,
        Date.now() - (typeof resumed.elapsedMs === 'number' && resumed.elapsedMs > 0 ? resumed.elapsedMs : 0),
      );
      const batchId = resumed.batchId ?? targetTask.batchId ?? null;
      if (batchId) {
        updateBatchTrackers((prev) => {
          const current = prev[batchId];
          if (!current) return prev;
          return { ...prev, [batchId]: registerBatchResume(current, resumed) };
        });
        if (settledBatchIdsRef.current.has(batchId)) {
          setSelectedReport(null);
          setPreview(null);
          setSelectedBatchTask({
            workspaceId: resumed.workspaceId,
            batchId,
            taskId: resumed.taskId,
          });
        } else {
          setFocusedBatchTaskId(resumed.taskId);
        }
      } else {
        store.clearSessionFailure(resumed.workspaceId);
        setSelectedReport(null);
        setSelectedBatchTask(null);
        setPreview(null);
      }
      useApp.setState((s) => ({
        tasks: {
          ...s.tasks,
          [resumed.workspaceId]: [
            resumed,
            ...(s.tasks[resumed.workspaceId] ?? []).filter(
              (t) => t.taskId !== resumed.taskId && t.taskId !== resumed.reviewId,
            ),
          ],
        },
      }));
    } catch (e) {
      store.setError(e);
    } finally {
      resumingTaskIdsRef.current.delete(targetTask.taskId);
      setResumingTaskIds((prev) => {
        if (!prev.has(targetTask.taskId)) return prev;
        const next = new Set(prev);
        next.delete(targetTask.taskId);
        return next;
      });
    }
  }

  async function retryBatchTask(failedTask: Task) {
    const batchId = failedTask.batchId ?? null;
    const store = useApp.getState();
    if (
      !batchId ||
      !failedTask.profileId ||
      retryingTaskIdsRef.current.has(failedTask.taskId) ||
      store.closing
    ) {
      return;
    }
    const ctx = batchContextRef.current[batchId];
    const tracker = batchTrackersRef.current[batchId];
    if (!ctx || !tracker) return;
    const snapshotIds = batchReusableSnapshotIds(
      tracker,
      failedTask,
      reportBatchId === batchId ? report?.snapshots : null,
    );
    retryingTaskIdsRef.current.add(failedTask.taskId);
    setRetryingTaskIds((prev) => {
      const next = new Set(prev);
      next.add(failedTask.taskId);
      return next;
    });
    try {
      const created = await call(
        window.collate.reviews.start({
          workspaceId: ctx.workspaceId,
          profileId: failedTask.profileId,
          ...(failedTask.model ? { model: failedTask.model } : {}),
          ...(ctx.skillId ? { skillId: ctx.skillId } : {}),
          intent: ctx.intent,
          repositories: ctx.repositories,
          batchId,
          ...(snapshotIds && snapshotIds.length > 0 ? { snapshotIds } : {}),
        }),
      );
      sessionReviewTasksRef.current.add(created.taskId);
      updateBatchTrackers((prev) => {
        const current = prev[batchId];
        if (!current) return prev;
        return { ...prev, [batchId]: registerBatchRetry(current, failedTask.taskId, created) };
      });
      setSettledBatchByWorkspace((prev) => {
        if (prev[ctx.workspaceId] !== batchId) return prev;
        const next = { ...prev };
        delete next[ctx.workspaceId];
        return next;
      });
      setSelectedReport(null);
      setPreview(null);
      if (settledBatchIdsRef.current.has(batchId)) {
        setSelectedBatchTask({
          workspaceId: ctx.workspaceId,
          batchId,
          taskId: created.taskId,
        });
      } else {
        setFocusedBatchTaskId(created.taskId);
      }
      useApp.setState((s) => ({
        tasks: {
          ...s.tasks,
          [created.workspaceId]: [
            created,
            ...(s.tasks[created.workspaceId] ?? []).filter((t) => t.taskId !== created.taskId),
          ],
        },
      }));
    } catch (e) {
      store.setError(e);
    } finally {
      retryingTaskIdsRef.current.delete(failedTask.taskId);
      setRetryingTaskIds((prev) => {
        if (!prev.has(failedTask.taskId)) return prev;
        const next = new Set(prev);
        next.delete(failedTask.taskId);
        return next;
      });
    }
  }

  const enqueuePushFail = useCallback((context: PushFailContext) => {
    setPushModalError(null);
    setPushFailQueue((prev) => [...prev.filter((item) => item.repoId !== context.repoId), context]);
  }, []);

  const clearPushFailForRepo = useCallback((repoId: string) => {
    setPushFailQueue((prev) => {
      const next = prev.filter((item) => item.repoId !== repoId);
      if (next.length !== prev.length) {
        pushRetrySeqRef.current++;
        setPushModalError(null);
      }
      return next;
    });
  }, []);

  const prepareResetTarget = useCallback(
    async (repoId: string, repoName: string, mode: 'soft' | 'hard'): Promise<ResetTarget> => {
      const plan = await call(window.collate.git.prepareReset({ repoId, mode }));
      return {
        planId: plan.planId,
        repoId: plan.repoId,
        repoName,
        branchName: plan.branchName || 'detached HEAD',
        branchRef: plan.branchRef,
        headOid: plan.headOid,
        targetOid: plan.targetOid,
        mode: plan.mode,
        discardPaths: plan.discardPaths,
        untrackedConflicts: plan.untrackedConflicts,
      };
    },
    [],
  );

  const handleRequestReset = useCallback(
    async (repository: Repository, mode: 'soft' | 'hard') => {
      if (resetBusyRef.current) return;
      const token = ++resetSeqRef.current;
      const store = useApp.getState();
      resetBusyRef.current = true;
      setResetBusy(true);
      store.setBusy(repository.id, true);
      try {
        const target = await prepareResetTarget(repository.id, repository.displayName, mode);
        if (token !== resetSeqRef.current) return;
        setResetTarget(target);
      } catch (e) {
        if (token !== resetSeqRef.current) return;
        store.notify('error', formatAppError(e, i18n.t), {
          title: i18n.t('workbench:changes.resetFailedTitle', { name: repository.displayName }),
        });
      } finally {
        store.setBusy(repository.id, false);
        if (token === resetSeqRef.current) {
          resetBusyRef.current = false;
          setResetBusy(false);
        }
      }
    },
    [prepareResetTarget],
  );

  const handleRefreshResetPlan = useCallback(async () => {
    if (!resetTarget || resetBusyRef.current) return;
    const token = ++resetSeqRef.current;
    const target = resetTarget;
    const store = useApp.getState();
    resetBusyRef.current = true;
    setResetBusy(true);
    store.setBusy(target.repoId, true);
    try {
      await store.refresh(target.repoId).catch(() => {});
      if (token !== resetSeqRef.current) return;
      const refreshed = await prepareResetTarget(target.repoId, target.repoName, target.mode);
      if (token !== resetSeqRef.current) return;
      setResetTarget(refreshed);
    } catch (e) {
      if (token !== resetSeqRef.current) return;
      setResetTarget(null);
      store.notify('error', formatAppError(e, i18n.t), {
        title: i18n.t('workbench:changes.resetFailedTitle', { name: target.repoName }),
      });
    } finally {
      store.setBusy(target.repoId, false);
      if (token === resetSeqRef.current) {
        resetBusyRef.current = false;
        setResetBusy(false);
      }
    }
  }, [resetTarget, prepareResetTarget]);

  const handleConfirmReset = useCallback(async () => {
    if (!resetTarget || resetBusyRef.current) return;
    if (resetTarget.mode === 'hard' && resetTarget.untrackedConflicts.length > 0) return;
    const token = ++resetSeqRef.current;
    const target = resetTarget;
    const store = useApp.getState();
    resetBusyRef.current = true;
    setResetBusy(true);
    store.setBusy(target.repoId, true);
    try {
      const result = await call(
        window.collate.git.reset({
          repoId: target.repoId,
          operationId: crypto.randomUUID(),
          mode: target.mode,
          expectedHeadOid: target.headOid,
          planId: target.planId,
          confirmDiscard: target.mode === 'hard' && target.discardPaths.length > 0,
          confirmDiscardCount: target.discardPaths.length,
        }),
      );
      useApp.setState((s) => ({ operations: { ...s.operations, [target.repoId]: result } }));
      await store.refresh(target.repoId).catch(() => {});
      if (token !== resetSeqRef.current) return;
      if (result.state === 'completed') {
        setResetTarget(null);
        clearPushFailForRepo(target.repoId);
        returnToStagedReady();
        const short = target.headOid.slice(0, 8);
        store.notify(
          'success',
          target.mode === 'hard'
            ? i18n.t('workbench:changes.resetHardDone', { short })
            : i18n.t('workbench:changes.resetSoftDone', { short }),
        );
      } else {
        if (
          result.error?.code === 'WORKTREE_DIRTY' ||
          result.error?.code === 'STATE_CHANGED' ||
          result.error?.code === 'UNTRACKED_CONFLICT'
        ) {
          // 预览与执行之间分支、改动集合或本地未跟踪冲突发生变化：向后端重新生成计划并留在弹窗内重新确认。
          try {
            const refreshed = await prepareResetTarget(target.repoId, target.repoName, target.mode);
            if (token !== resetSeqRef.current) return;
            setResetTarget(refreshed);
          } catch {
            if (token !== resetSeqRef.current) return;
            setResetTarget(null);
          }
          store.notify(
            'error',
            result.error ? formatAppError(result.error, i18n.t) : i18n.t('workbench:changes.resetFailed'),
            {
              id: `op:${result.id}`,
              title: i18n.t('workbench:changes.resetFailedTitle', { name: target.repoName }),
            },
          );
          return;
        }
        setResetTarget(null);
        store.notify(
          'error',
          result.error ? formatAppError(result.error, i18n.t) : i18n.t('workbench:changes.resetFailed'),
          {
            id: `op:${result.id}`,
            title: i18n.t('workbench:changes.resetFailedTitle', { name: target.repoName }),
          },
        );
      }
    } catch (e) {
      if (token !== resetSeqRef.current) return;
      store.setError(e);
      setResetTarget(null);
    } finally {
      store.setBusy(target.repoId, false);
      if (token === resetSeqRef.current) {
        resetBusyRef.current = false;
        setResetBusy(false);
      }
    }
  }, [resetTarget, clearPushFailForRepo, returnToStagedReady, prepareResetTarget]);

  const handlePushModalRetry = useCallback(async () => {
    if (!activePushFail || pushModalBusy) return;
    const current = activePushFail;
    const token = ++pushRetrySeqRef.current;
    const store = useApp.getState();
    setPushModalBusy('push');
    setPushModalError(null);
    store.setBusy(current.repoId, true);
    try {
      const next = await call(
        current.operation.actualCommitOid
          ? window.collate.git.push({
              repoId: current.repoId,
              operationId: crypto.randomUUID(),
              retryOperationId: current.operation.id,
            })
          : window.collate.git.push({
              repoId: current.repoId,
              operationId: crypto.randomUUID(),
            }),
      );
      if (token !== pushRetrySeqRef.current) return;
      useApp.setState((s) => ({ operations: { ...s.operations, [current.repoId]: next } }));
      await store.refresh(current.repoId);
      if (token !== pushRetrySeqRef.current) return;
      if (!next.error) {
        setPushFailQueue((prev) => prev.filter((item) => item.repoId !== current.repoId));
        store.notify('success', i18n.t('workbench:changes.pushedToast'));
      } else {
        const refreshed = useApp.getState().statuses[current.repoId];
        setPushFailQueue((prev) =>
          prev.map((item) =>
            item.repoId === current.repoId
              ? buildPushFailContext({
                  repoId: current.repoId,
                  repoName: current.repoName,
                  branchName: refreshed?.branchName ?? current.branchName,
                  branchRef: refreshed ? refreshed.expected.branchRef : current.branchRef,
                  operation: next,
                  headOid: current.commitOid ?? refreshed?.expected.headOid,
                  redoMessage: current.redoMessage,
                  fromCommit: current.fromCommit,
                  aheadCount: refreshed?.upstream?.ahead ?? current.aheadCount,
                })
              : item,
          ),
        );
      }
    } catch (e) {
      if (token !== pushRetrySeqRef.current) return;
      setPushModalError(formatAppError(e, i18n.t));
    } finally {
      if (token === pushRetrySeqRef.current) setPushModalBusy(null);
      store.setBusy(current.repoId, false);
    }
  }, [activePushFail, pushModalBusy]);

  const handlePushModalReset = useCallback(async () => {
    if (!activePushFail || !activePushFail.commitOid || pushModalBusy) return;
    const current = activePushFail;
    const targetOid = current.commitOid!;
    const store = useApp.getState();
    setPushModalBusy('reset');
    setPushModalError(null);
    store.setBusy(current.repoId, true);
    try {
      const result = await call(
        window.collate.git.reset({
          repoId: current.repoId,
          operationId: crypto.randomUUID(),
          mode: 'soft',
          expectedHeadOid: targetOid,
          expectedBranchRef: current.branchRef,
        }),
      );
      useApp.setState((s) => ({ operations: { ...s.operations, [current.repoId]: result } }));
      if (result.state === 'completed') {
        if (current.redoMessage && !useApp.getState().drafts[current.repoId]?.text.trim()) {
          useApp.getState().edit(current.repoId, current.redoMessage);
        }
        await store.refresh(current.repoId);
        pushRetrySeqRef.current++;
        setPushFailQueue((prev) => prev.filter((item) => item.repoId !== current.repoId));
        returnToStagedReady();
        store.notify('success', i18n.t('workbench:changes.undoCommitDone', { short: targetOid.slice(0, 8) }));
      } else {
        setPushModalError(
          result.error ? formatAppError(result.error, i18n.t) : i18n.t('workbench:changes.undoCommitFailed'),
        );
      }
    } catch (e) {
      setPushModalError(formatAppError(e, i18n.t));
    } finally {
      setPushModalBusy(null);
      store.setBusy(current.repoId, false);
    }
  }, [activePushFail, pushModalBusy, returnToStagedReady]);

  const handlePushModalClose = useCallback(() => {
    if (pushModalBusy === 'reset') return;
    pushRetrySeqRef.current++;
    setPushModalBusy(null);
    setPushModalError(null);
    setPushFailQueue((prev) => prev.slice(1));
  }, [pushModalBusy]);

  const submit = useCallback(
    async (targets: Repository[], push: boolean) => {
      const store = useApp.getState();
      if (
        store.closing ||
        targets.some(
          (r) =>
            store.busy[r.id] ||
            store.drafts[r.id]?.generating ||
            !store.statuses[r.id] ||
            store.statuses[r.id].indexConflict ||
            !store.drafts[r.id]?.text.trim(),
        )
      )
        return;
      const submittedEdits = new Map(targets.map((r) => [r.id, store.drafts[r.id]?.edit ?? 0]));
      const submittedTexts = new Map(targets.map((r) => [r.id, store.drafts[r.id]?.text ?? '']));
      targets.forEach((r) => store.setBusy(r.id, true));
      try {
        const inputs = [];
        for (const repo of targets) {
          const draft = await store.saveDraft(repo.id);
          inputs.push({
            repoId: repo.id,
            draftVersion: draft.editVersion,
          });
        }
        const results = await call(
          window.collate.commits.submit({ workspaceId: store.activeId, repositories: inputs, push }),
        );
        useApp.setState((s) => ({
          operations: { ...s.operations, ...Object.fromEntries(results.map((op) => [op.repoId, op])) },
          drafts: clearCommittedDrafts(s.drafts, results, submittedEdits),
        }));
        await store.refresh();
        void store.persist().catch(store.setError);
        const failed = results.filter((operation) => operation.error);
        if (failed.length) {
          const latestStatuses = useApp.getState().statuses;
          for (const operation of failed) {
            if (isPushFailedOperation(operation)) {
              const latest = latestStatuses[operation.repoId];
              enqueuePushFail(
                buildPushFailContext({
                  repoId: operation.repoId,
                  repoName: repoName(operation.repoId),
                  branchName: latest?.branchName,
                  branchRef: latest?.expected.branchRef ?? null,
                  operation,
                  headOid: latest?.expected.headOid,
                  redoMessage: submittedTexts.get(operation.repoId),
                  fromCommit: true,
                  aheadCount: latest?.upstream?.ahead,
                }),
              );
              continue;
            }
            store.notify('error', formatAppError(operation.error!, i18n.t), {
              id: `op:${operation.id}`,
              title: i18n.t('workbench:changes.opFailedTitle', {
                name: repoName(operation.repoId),
                state: opStateLabel(operation.state, 'workbench:changes.commitIncomplete'),
              }),
              ttl: 0,
              action:
                operation.state === 'commit_outcome_unknown'
                  ? {
                      label: i18n.t('workbench:changes.reconcileAction'),
                      run: () => void reconcileOperation(operation),
                    }
                  : undefined,
            });
          }
        } else {
          store.notify(
            'success',
            i18n.t(push ? 'workbench:changes.committedAndPushedToast' : 'workbench:changes.committedToast'),
          );
        }
      } catch (e) {
        store.setError(e);
      } finally {
        targets.forEach((r) => store.setBusy(r.id, false));
      }
    },
    [enqueuePushFail],
  );

  const leftWidth = Math.max(256, Math.min(500, ui.leftWidth));
  const reportCount = tasks.filter((t) => t.reportId).length;
  const panelRefreshLabel =
    ui.sidebar === 'files'
      ? t('workbench:rail.refreshFiles')
      : ui.sidebar === 'commit'
        ? t('workbench:rail.refreshRepos')
        : ui.sidebar === 'history'
          ? t('workbench:rail.refreshHistory')
          : t('workbench:rail.refreshReports');

  const refreshSidebarPanel = useCallback(async () => {
    const store = useApp.getState();
    const workspaceId = store.activeId;
    if (!workspaceId) return;
    const tab = ui.sidebar;
    const seq = ++panelRefreshSeqRef.current;
    setPanelRefreshing(true);
    try {
      if (tab === 'reports') {
        await store.refresh(undefined, { skipRepoDetails: true });
        if (useApp.getState().activeId === workspaceId && panelRefreshSeqRef.current === seq) {
          setReportRefreshToken((n) => n + 1);
        }
        return;
      }
      let activeCapabilities = store.capabilities;
      if (!activeCapabilities?.git && (tab === 'commit' || tab === 'history')) {
        activeCapabilities = await call(window.collate.git.configure({ mode: 'recheck' }));
        useApp.setState({ capabilities: activeCapabilities });
      }
      if (activeCapabilities?.git) {
        await call(window.collate.repository.discover({ workspaceId }));
      }
      await store.refresh();
      if (useApp.getState().activeId === workspaceId && panelRefreshSeqRef.current === seq) {
        if (tab === 'history') {
          setHistoryRefreshToken((n) => n + 1);
        } else if (tab === 'files') {
          setFilesRefreshToken((n) => n + 1);
        }
      }
    } catch (e) {
      if (useApp.getState().activeId === workspaceId) store.setError(e);
    } finally {
      if (panelRefreshSeqRef.current === seq) setPanelRefreshing(false);
    }
  }, [ui.sidebar]);

  function resize(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0) return;
    event.preventDefault();
    const handle = event.currentTarget;
    const start = event.clientX;
    const initial = leftWidth;
    let current = initial;
    let finished = false;
    const dragLock = beginResizeDrag('col');
    handle.classList.add('dragging');
    handle.setPointerCapture(event.pointerId);
    const onMove = (e: PointerEvent) => {
      e.preventDefault();
      const raw = initial + (e.clientX - start);
      current = Math.max(256, Math.min(500, raw));
      dragLock.setCursor(raw <= 256 ? 'col-e' : raw >= 500 ? 'col-w' : 'col');
      shellRef.current?.style.setProperty('--left-w', `${current}px`);
    };
    const onUp = () => {
      if (finished) return;
      finished = true;
      dragLock.end();
      handle.classList.remove('dragging');
      document.removeEventListener('pointermove', onMove);
      document.removeEventListener('pointerup', onUp);
      document.removeEventListener('pointercancel', onUp);
      handle.removeEventListener('lostpointercapture', onUp);
      if (current !== initial) useApp.getState().setUi({ leftWidth: current });
    };
    document.addEventListener('pointermove', onMove);
    document.addEventListener('pointerup', onUp);
    document.addEventListener('pointercancel', onUp);
    handle.addEventListener('lostpointercapture', onUp);
  }

  function switchTab(tab: 'files' | 'commit' | 'history' | 'reports') {
    const store = useApp.getState();
    if (ui.sidebar === tab && !ui.collapsed) store.setUi({ collapsed: true });
    else store.setUi({ sidebar: tab, collapsed: false });
  }

  const unstagedCount = effectiveRepos.reduce(
    (total, r) =>
      total + (statuses[r.id]?.entries.filter((e) => isUntracked(e) || isWorktreeChanged(e)).length ?? 0),
    0,
  );

  const totalSelectedRepoFiles = useMemo(
    () =>
      reviewRepos.reduce(
        (sum, sel) =>
          sum +
          countSelectedDirectoryFiles(
            repoTrees[repoTreeKey(sel.repoId, 'working', sel.targetKind)],
            sel.paths,
            sel.pathKinds,
            platform,
          ),
        0,
      ),
    [reviewRepos, repoTrees, platform],
  );
  const anyRepoTreeLoading = useMemo(
    () =>
      reviewRepos.some((sel) => Boolean(repoTreeLoading[repoTreeKey(sel.repoId, 'working', sel.targetKind)])),
    [reviewRepos, repoTreeLoading],
  );
  const anyRepoTreeTruncated = useMemo(
    () =>
      reviewRepos.some((sel) =>
        Boolean(repoTrees[repoTreeKey(sel.repoId, 'working', sel.targetKind)]?.truncated),
      ),
    [reviewRepos, repoTrees],
  );

  function closeHistory(repoId: string, oid?: string) {
    if (preview?.kind === 'commit' && preview.repoId === repoId && (!oid || preview.commitOid === oid))
      closePreview();
  }

  const showToolbarAction = showToolbarReviewButton({
    running,
    hasReport: Boolean(report),
    commitReadyVisible: commitMode && showCommitReady,
    repoReadyVisible: codebaseReadyVisible,
  });

  const liveUsage = useMemo(() => normalizeUsage(task?.usage), [task?.usage]);
  const focusedLiveUsage = useMemo(() => normalizeUsage(focusedBatchTask?.usage), [focusedBatchTask?.usage]);
  const activeBatchTaskUsage = useMemo(
    () => normalizeUsage(activeBatchTask?.usage),
    [activeBatchTask?.usage],
  );

  const readyEngineSummary = isMultiModel
    ? selectedSkill
      ? selectedSkill.name
      : t('workbench:workbench.defaultBuiltinSkill')
    : currentProfile
      ? [selectedSkill ? selectedSkill.name : null, currentProfile.name, activeModel]
          .filter(Boolean)
          .join(' · ')
      : t('workbench:workbench.noProviderConfigured');

  const renderMultiModelQueueSection = () =>
    isMultiModel ? (
      <div className="ready-card-sec ready-models-sec">
        <div className="ready-sec-label">
          <span>{t('workbench:workbench.multiModelQueueTitle')}</span>
          <span className="ready-models-hint">{t('workbench:workbench.multiModelQueueHint')}</span>
        </div>
        <div className="ready-model-chips">
          {activeSelections.map((sel) => (
            <span key={encodeModelChoice(sel.profileId, sel.model)} className="ready-model-chip">
              <FileText size={11} className="ready-model-chip-ic" aria-hidden="true" />
              <span className="ready-model-chip-name mono" title={sel.model}>
                {sel.model}
              </span>
              <button
                type="button"
                className="ready-model-chip-x"
                aria-label={t('workbench:workbench.multiModelRemoveAria', { model: sel.model })}
                onClick={() => handleToggleModel(sel.profileId, sel.model)}
              >
                <X size={11} />
              </button>
            </span>
          ))}
        </div>
      </div>
    ) : null;

  const renderInterruptedTaskCard = (targetTask: Task, options: { singleModel?: boolean } = {}) => {
    const isFailed = targetTask.state === 'failed';
    const isSingle = Boolean(options.singleModel);
    const taskUsage = normalizeUsage(targetTask.usage);
    const elapsedMs =
      typeof targetTask.elapsedMs === 'number' && targetTask.elapsedMs > 0
        ? targetTask.elapsedMs
        : targetTask.orchestration?.startedAt && targetTask.orchestration?.updatedAt
          ? Math.max(0, targetTask.orchestration.updatedAt - targetTask.orchestration.startedAt)
          : null;
    const metricParts: string[] = [];
    if (elapsedMs !== null) {
      metricParts.push(
        t(isFailed ? 'common:usage.ranBeforeAbort' : 'common:usage.ranBeforeStop', {
          duration: formatDuration(elapsedMs),
        }),
      );
    }
    if (taskUsage && taskUsage.totalTokens > 0) {
      metricParts.push(
        `${t('common:usage.consumedPrefix')} ${formatTokenCompact(taskUsage.totalTokens)} tokens`,
      );
    }
    if (typeof targetTask.toolCalls === 'number' && targetTask.toolCalls > 0) {
      metricParts.push(t('common:counts.toolCallsFull', { count: targetTask.toolCalls }));
    }
    const canResume = Boolean(targetTask.resumable && !targetTask.external);
    const isResuming = resumingTaskIds.has(targetTask.taskId);
    const handleSingleBack = () => {
      if (commitMode) setShowCommitReady(true);
      else if (repoMode && reviewRepos.length > 0) setShowRepoReady(true);
      useApp.getState().clearSessionFailure(activeId);
    };
    const isRetrying = retryingTaskIds.has(targetTask.taskId);
    const canRetryBatch = Boolean(
      !isSingle && targetTask.batchId && batchContextRef.current[targetTask.batchId] && targetTask.profileId,
    );
    const singleRestartDisabled =
      (commitMode ? !reviewCommits.length : repoMode ? !reviewRepos.length : !fileCount) ||
      busyReviewStart ||
      closing;
    const showProfileSettings = isFailed && needsProfileSettings(targetTask.error);
    const restartIsPrimary = !canResume && !showProfileSettings;

    if (isFailed) {
      return (
        <div className="report-empty-failure">
          <AlertTriangle size={22} className="danger" />
          <p className="report-empty-title">
            {targetTask.model
              ? `${targetTask.model} · ${t('workbench:workbench.reviewFailedTitle')}`
              : t('workbench:workbench.reviewFailedTitle')}
          </p>
          <p className="report-empty-reason">
            {targetTask.error
              ? formatAppError(targetTask.error, t)
              : t('workbench:workbench.reviewFailedToast')}
          </p>
          {metricParts.length > 0 && (
            <p
              className="report-empty-usage mono"
              title={taskUsage ? formatUsageSummaryTitle(taskUsage, targetTask.toolCalls, t) : undefined}
            >
              {metricParts.join(' · ')}
            </p>
          )}
          <div className="report-empty-actions">
            {showProfileSettings && (
              <button className="btn primary small" onClick={() => setSettingsTab('providers')}>
                {t('workbench:workbench.checkModelConfig')}
              </button>
            )}
            {canResume && (
              <button
                type="button"
                className={`btn small ${showProfileSettings ? 'ghost' : 'primary'}`}
                disabled={isResuming || isRetrying || closing}
                onClick={() => void resumeTask(targetTask)}
              >
                {isResuming ? <span className="spinner sm" /> : <Play size={12} />}
                {t('common:actions.continue')}
              </button>
            )}
            {isSingle ? (
              <button
                type="button"
                className={`btn small ${restartIsPrimary ? 'primary' : 'ghost'}`}
                disabled={singleRestartDisabled || isResuming}
                onClick={() => (profileId ? void startReview() : setSettingsTab('providers'))}
              >
                <RotateCcw size={12} />
                {t('common:actions.restartReview')}
              </button>
            ) : (
              canRetryBatch && (
                <button
                  type="button"
                  className={`btn small ${restartIsPrimary ? 'primary' : 'ghost'}`}
                  disabled={isRetrying || isResuming || closing}
                  onClick={() => void retryBatchTask(targetTask)}
                >
                  {isRetrying ? <span className="spinner sm" /> : <RotateCcw size={12} />}
                  {t('common:actions.restartReview')}
                </button>
              )
            )}
            {isSingle && (
              <button type="button" className="btn ghost small" onClick={handleSingleBack}>
                {t('common:actions.back')}
              </button>
            )}
          </div>
        </div>
      );
    }

    return (
      <div className="batch-cancelled-card">
        <Square size={18} className="muted" />
        <p className="batch-cancelled-title">
          {targetTask.model
            ? `${targetTask.model} · ${t(isSingle ? 'workbench:workbench.reviewStoppedTitle' : 'workbench:workbench.batchModelCancelledTitle')}`
            : t(
                isSingle
                  ? 'workbench:workbench.reviewStoppedTitle'
                  : 'workbench:workbench.batchModelCancelledTitle',
              )}
        </p>
        <p className="report-empty-reason">
          {t(
            isSingle
              ? 'workbench:workbench.reviewStoppedHint'
              : 'workbench:workbench.batchModelCancelledHint',
          )}
        </p>
        {metricParts.length > 0 && (
          <p
            className="report-empty-usage mono"
            title={taskUsage ? formatUsageSummaryTitle(taskUsage, targetTask.toolCalls, t) : undefined}
          >
            {metricParts.join(' · ')}
          </p>
        )}
        <div className="report-empty-actions">
          {canResume && (
            <button
              type="button"
              className="btn primary small"
              disabled={isResuming || isRetrying || closing}
              onClick={() => void resumeTask(targetTask)}
            >
              {isResuming ? <span className="spinner sm" /> : <Play size={12} />}
              {t('common:actions.continue')}
            </button>
          )}
          {isSingle ? (
            <button
              type="button"
              className={`btn small ${canResume ? 'ghost' : 'primary'}`}
              disabled={singleRestartDisabled || isResuming}
              onClick={() => (profileId ? void startReview() : setSettingsTab('providers'))}
            >
              <RotateCcw size={12} />
              {t('common:actions.restartReview')}
            </button>
          ) : (
            canRetryBatch && (
              <button
                type="button"
                className={`btn small ${canResume ? 'ghost' : 'primary'}`}
                disabled={isRetrying || isResuming || closing}
                onClick={() => void retryBatchTask(targetTask)}
              >
                {isRetrying ? <span className="spinner sm" /> : <RotateCcw size={12} />}
                {t('common:actions.restartReview')}
              </button>
            )
          )}
          {isSingle && (
            <button type="button" className="btn ghost small" onClick={handleSingleBack}>
              {t('common:actions.back')}
            </button>
          )}
        </div>
      </div>
    );
  };

  const renderScopeReadyView = (activeMode: 'staged' | 'codebase') => {
    const isCodebase = activeMode === 'codebase';
    const selectedGitRepoCount = reviewRepos.filter((item) => item.targetKind !== 'workspace').length;
    const allWorkspaceOnly =
      reviewRepos.length > 0 && reviewRepos.every((item) => item.targetKind === 'workspace');
    const isMixedTargets = hasWorkspaceTarget && selectedGitRepoCount > 0;
    const heroTitle = !isCodebase
      ? fileCount > 0
        ? t('workbench:workbench.stagedReadyTitle')
        : t('workbench:workbench.stagedEmptyTitle')
      : !hasGitRepos && reviewRepos.length === 0
        ? t('workbench:workbench.workspaceEmptyTitle')
        : hasGitRepos && !hasWorkspaceTarget
          ? t('workbench:workbench.repoReadyTitle')
          : t('workbench:workbench.codebaseReadyTitle');
    const modKey = platform === 'darwin' ? '⌘' : 'Ctrl';

    return (
      <div className={`report-empty is-ready-view${isCodebase ? ' repo-ready-view' : ''}`}>
        <div className="ready-wrap">
          <div className="ready-hero">
            <span className="ready-mark">
              {!isCodebase ? (
                <ShieldCheck size={20} />
              ) : hasGitRepos && !allWorkspaceOnly ? (
                <FolderGit2 size={20} />
              ) : (
                <Folder size={20} />
              )}
            </span>
            <h1>{heroTitle}</h1>
            <span className="spacer" />
            {hasGitRepos && (
              <Segmented
                className="ready-mode-seg"
                role="tablist"
                aria-label={t('workbench:workbench.reviewScopeModeAria')}
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={!isCodebase}
                  className={!isCodebase ? 'active' : ''}
                  onClick={isCodebase ? clearReviewRepos : undefined}
                >
                  {t('workbench:workbench.modeStaged')}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={isCodebase}
                  className={isCodebase ? 'active' : ''}
                  onClick={!isCodebase ? enterRepoReady : undefined}
                >
                  {t('workbench:workbench.modeCodebase')}
                </button>
              </Segmented>
            )}
          </div>

          <div className="ready-card">
            {!isCodebase ? (
              <div key="staged" className="ready-card-sec ready-mode-enter">
                <div className="ready-sec-label">
                  <span>{t('workbench:workbench.stagedScope')}</span>
                  <span className="tabular">
                    {t('workbench:workbench.stagedScopeStats', {
                      repos: t('common:counts.repos', { count: repos.length }),
                      files: t('common:counts.files', { count: fileCount }),
                    })}
                  </span>
                </div>
                {stagedItems.length > 0 ? (
                  (() => {
                    const visibleStaged = stagedItems.slice(0, 16);
                    const labels = formatScopeChipLabels(
                      visibleStaged.map(({ repo, entry }) => ({
                        path: entry.displayPath,
                        repoName: repos.length > 1 ? repo.displayName : undefined,
                      })),
                    );
                    return (
                      <ScrollArea viewportClassName="scope-chips">
                        {visibleStaged.map(({ repo, entry }, idx) => {
                          const glyph = glyphOf(entry, true);
                          return (
                            <button
                              key={`${repo.id}:${entry.pathKey}`}
                              className="scope-chip"
                              data-preview-trigger
                              title={`${repo.displayName}/${entry.displayPath}`}
                              onClick={() =>
                                openPreview({
                                  kind: 'change',
                                  repoId: repo.id,
                                  pathKey: entry.pathKey,
                                  oldPathKey: entry.oldPathKey ?? undefined,
                                  group: 'index',
                                  title: entry.displayPath,
                                  position: 'drawer',
                                  origin: 'left',
                                })
                              }
                            >
                              <span className={`file-status ${glyph.kind}`}>{glyph.letter}</span>
                              <span className="scope-chip-name">{labels[idx].name}</span>
                              {labels[idx].hint && (
                                <span className="scope-chip-hint">{labels[idx].hint}</span>
                              )}
                            </button>
                          );
                        })}
                        {stagedItems.length > 16 && (
                          <span className="pill">
                            {t('common:counts.moreFiles', { count: stagedItems.length - 16 })}
                          </span>
                        )}
                      </ScrollArea>
                    );
                  })()
                ) : (
                  <p className="muted">{t('workbench:workbench.stagedEmptyHint')}</p>
                )}
              </div>
            ) : (
              <div key="codebase" className="ready-card-sec ready-mode-enter">
                <div className="ready-sec-label">
                  <span>
                    {reviewRepos.length === 0 || allWorkspaceOnly || isMixedTargets
                      ? t('workbench:workbench.reviewScopeLabel')
                      : t('workbench:workbench.selectedRepos')}
                  </span>
                  <div className="repo-scope-tools">
                    {hasGitRepos && effectiveRepos.length > selectedGitRepoCount && (
                      <button type="button" className="text-button" onClick={addAllReposToReview}>
                        {t('workbench:workbench.addAllRepos')}
                      </button>
                    )}
                    {!hasGitRepos && reviewRepos.length === 0 && activeWorkspace && (
                      <button type="button" className="text-button" onClick={addWholeWorkspaceToReview}>
                        {t('workbench:workbench.addWholeWorkspaceBtn')}
                      </button>
                    )}
                    {reviewRepos.length === 0 ? (
                      <span className="muted">{t('workbench:workbench.scopeEmptyBadge')}</span>
                    ) : allWorkspaceOnly ? (
                      <>
                        {!anyRepoTreeLoading && (
                          <span className="tabular">
                            {t('common:counts.files', { count: totalSelectedRepoFiles })}
                          </span>
                        )}
                        {!anyRepoTreeLoading && anyRepoTreeTruncated && (
                          <span
                            className="scope-truncated-tag"
                            title={t('workbench:workbench.scopeTreeTruncatedTitle')}
                          >
                            {t('workbench:workbench.scopeTreeTruncated')}
                          </span>
                        )}
                      </>
                    ) : isMixedTargets ? (
                      <>
                        <span className="tabular">
                          {t('workbench:workbench.selectedTargetsCount', { count: reviewRepos.length })}
                          {!anyRepoTreeLoading && (
                            <> · {t('common:counts.files', { count: totalSelectedRepoFiles })}</>
                          )}
                        </span>
                        {!anyRepoTreeLoading && anyRepoTreeTruncated && (
                          <span
                            className="scope-truncated-tag"
                            title={t('workbench:workbench.scopeTreeTruncatedTitle')}
                          >
                            {t('workbench:workbench.scopeTreeTruncated')}
                          </span>
                        )}
                      </>
                    ) : (
                      <span className="tabular">
                        {t('common:counts.repos', { count: reviewRepos.length })}
                        {!anyRepoTreeLoading && (
                          <> · {t('common:counts.files', { count: totalSelectedRepoFiles })}</>
                        )}
                      </span>
                    )}
                  </div>
                </div>
                {reviewRepos.length === 0 ? (
                  <div className="scope-empty-box">
                    <p className="muted">{t('workbench:workbench.workspaceEmptyHint', { mod: modKey })}</p>
                    <div className="scope-empty-actions">
                      {(ui.sidebar !== 'files' || ui.collapsed) && (
                        <button type="button" className="btn small" onClick={openFilesSidebar}>
                          <Files size={12} />
                          {t('workbench:explorer.browseFilesBtn')}
                        </button>
                      )}
                      {!hasGitRepos && activeWorkspace && (
                        <button type="button" className="btn small ghost" onClick={addWholeWorkspaceToReview}>
                          <Folder size={12} />
                          {t('workbench:workbench.addWholeWorkspaceBtn')}
                        </button>
                      )}
                    </div>
                  </div>
                ) : (
                  <>
                    <div className="commit-target-list">
                      {reviewRepos.map((sel) => {
                        const isWorkspaceTarget = sel.targetKind === 'workspace';
                        const treeKey = repoTreeKey(sel.repoId, 'working', sel.targetKind);
                        const tree = repoTrees[treeKey];
                        const treeLoading = Boolean(repoTreeLoading[treeKey]);
                        const branch = isWorkspaceTarget ? undefined : statuses[sel.repoId]?.branchName;
                        const isExpanded = expandedDirRepos.has(sel.repoId);
                        const dirQuery = (dirQueries[sel.repoId] ?? '').trim().toLowerCase();
                        const filteredDirs = tree
                          ? dirQuery
                            ? tree.directories.filter((d) => d.path.toLowerCase().includes(dirQuery))
                            : tree.directories
                          : [];
                        const selectedCount = countSelectedDirectoryFiles(
                          tree,
                          sel.paths,
                          sel.pathKinds,
                          platform,
                        );
                        const hasFileSelection = sel.paths.some(
                          (p) => !isDirectoryScopePath(tree, sel.pathKinds, p, platform),
                        );
                        return (
                          <div className="commit-target-card repo-target-card" key={sel.repoId}>
                            <div className="commit-target-head">
                              <span className="pill accent">
                                {isWorkspaceTarget && <Folder size={10} />}
                                {sel.repoName}
                              </span>
                              {branch && (
                                <span className="repo-branch" title={branch}>
                                  <GitBranch size={10} />
                                  <span>{branch}</span>
                                </span>
                              )}
                              <span className="commit-target-sub tabular">
                                {treeLoading
                                  ? t('workbench:workbench.counting')
                                  : tree
                                    ? sel.paths.length > 0
                                      ? t('workbench:workbench.selectedFilesRatio', {
                                          selected: selectedCount,
                                          total: tree.totalFiles,
                                        })
                                      : t('common:counts.files', { count: tree.totalFiles })
                                    : '—'}
                                {!treeLoading && tree?.truncated && (
                                  <span
                                    className="scope-truncated-tag"
                                    title={t('workbench:workbench.scopeTreeTruncatedTitle')}
                                  >
                                    {t('workbench:workbench.scopeTreeTruncated')}
                                  </span>
                                )}
                              </span>
                              <span className="spacer" />
                              <button
                                type="button"
                                className={`tool-chip ${isExpanded || sel.paths.length > 0 ? 'ai' : ''}`}
                                aria-expanded={isExpanded}
                                aria-label={t('workbench:workbench.filterDirsAria', {
                                  name: sel.repoName,
                                })}
                                onClick={() => toggleExpandRepoDirs(sel.repoId, sel.targetKind)}
                              >
                                <FolderTree size={11} />
                                {sel.paths.length > 0
                                  ? hasFileSelection
                                    ? t('workbench:workbench.scopeItemsCount', {
                                        count: sel.paths.length,
                                      })
                                    : t('workbench:workbench.dirsCount', { count: sel.paths.length })
                                  : t('workbench:workbench.filterDirs')}
                                <ChevronRight size={11} className={`chev-rot ${isExpanded ? 'open' : ''}`} />
                              </button>
                              <button
                                type="button"
                                className="icon-btn xs"
                                title={t('workbench:changes.removeFromReviewScope')}
                                aria-label={t('workbench:workbench.removeRepoAria', {
                                  name: sel.repoName,
                                })}
                                onClick={() => removeReviewRepo(sel.repoId)}
                              >
                                <X size={12} />
                              </button>
                            </div>
                            {sel.paths.length > 0 && (
                              <ScrollArea viewportClassName="scope-chips">
                                {sel.paths.map((itemPath) => {
                                  const isDir = isDirectoryScopePath(tree, sel.pathKinds, itemPath, platform);
                                  const displayLabel = isDir ? `${itemPath}/` : itemPath;
                                  return (
                                    <button
                                      type="button"
                                      key={itemPath}
                                      className={`scope-chip dir-chip ${isDir ? 'is-dir' : 'is-file'}`}
                                      title={t('workbench:workbench.removePathFilterTitle', {
                                        path: displayLabel,
                                      })}
                                      onClick={() => toggleRepoDirFilter(sel.repoId, itemPath)}
                                    >
                                      {isDir ? <Folder size={11} /> : <FileCode2 size={11} />}
                                      <span className="scope-chip-name">{displayLabel}</span>
                                      <X size={10} />
                                    </button>
                                  );
                                })}
                              </ScrollArea>
                            )}
                            <Collapsible open={isExpanded}>
                              <div className="dir-filter-panel">
                                <div className="dir-filter-bar">
                                  <div className="filter-box dir-filter-search">
                                    <Search size={11} />
                                    <input
                                      value={dirQueries[sel.repoId] ?? ''}
                                      placeholder={t('workbench:workbench.filterDirPlaceholder')}
                                      aria-label={t('workbench:workbench.searchDirAria', {
                                        name: sel.repoName,
                                      })}
                                      onChange={(e) =>
                                        setDirQueries((prev) => ({
                                          ...prev,
                                          [sel.repoId]: e.target.value,
                                        }))
                                      }
                                    />
                                    {dirQueries[sel.repoId] && (
                                      <button
                                        type="button"
                                        className="icon-btn xs"
                                        aria-label={t('workbench:workbench.clearDirSearchAria')}
                                        onClick={() =>
                                          setDirQueries((prev) => ({ ...prev, [sel.repoId]: '' }))
                                        }
                                      >
                                        <X size={10} />
                                      </button>
                                    )}
                                  </div>
                                  {sel.paths.length > 0 && (
                                    <button
                                      type="button"
                                      className="text-button"
                                      onClick={() => clearRepoDirFilter(sel.repoId)}
                                    >
                                      {t('workbench:workbench.allFiles')}
                                    </button>
                                  )}
                                </div>
                                {tree?.truncated && (
                                  <div className="dir-filter-truncated">
                                    {t('workbench:workbench.scopeTreeTruncatedTitle')}
                                  </div>
                                )}
                                {treeLoading && !tree ? (
                                  <div className="dir-filter-empty">
                                    <span className="spinner sm" />
                                    {t('workbench:workbench.loadingDirs')}
                                  </div>
                                ) : filteredDirs.length === 0 ? (
                                  <div className="dir-filter-empty">
                                    {tree && tree.directories.length === 0
                                      ? tree.totalFiles === 0
                                        ? isWorkspaceTarget
                                          ? t('workbench:workbench.noReviewableFilesWorkspace')
                                          : t('workbench:workbench.noReviewableFiles')
                                        : isWorkspaceTarget
                                          ? t('workbench:workbench.noSubdirsWorkspace')
                                          : t('workbench:workbench.noSubdirs')
                                      : t('workbench:workbench.noMatchingDirs')}
                                  </div>
                                ) : (
                                  <ScrollArea
                                    viewportClassName="dir-filter-list"
                                    viewportProps={{
                                      role: 'group',
                                      'aria-label': t('workbench:workbench.selectDirsAria'),
                                    }}
                                  >
                                    {filteredDirs.map((entry) => {
                                      const depth = entry.path.split('/').length - 1;
                                      const cov = directoryCoverage(sel.paths, entry.path, platform);
                                      const checked = cov !== 'none';
                                      return (
                                        <button
                                          type="button"
                                          key={entry.path}
                                          className={`dir-filter-row ${checked ? 'selected' : ''} ${cov === 'ancestor' ? 'covered' : ''}`}
                                          style={{ paddingLeft: 8 + Math.min(depth, 5) * 14 }}
                                          disabled={cov === 'ancestor'}
                                          title={
                                            cov === 'ancestor'
                                              ? t('workbench:workbench.dirCoveredByParent')
                                              : t('workbench:workbench.dirFilesTitle', {
                                                  path: entry.path,
                                                  count: entry.fileCount,
                                                })
                                          }
                                          onClick={() => toggleRepoDirFilter(sel.repoId, entry.path)}
                                        >
                                          <span className={`dir-check ${checked ? 'on' : ''}`}>
                                            {checked && <Check size={10} />}
                                          </span>
                                          <span className="dir-path mono">{entry.path}/</span>
                                          <span className="dir-count tabular">{entry.fileCount}</span>
                                        </button>
                                      );
                                    })}
                                  </ScrollArea>
                                )}
                              </div>
                            </Collapsible>
                          </div>
                        );
                      })}
                    </div>
                  </>
                )}
              </div>
            )}

            {renderMultiModelQueueSection()}

            <div className="ready-foot">
              <div className="ready-engine-info">
                <span>{readyEngineSummary}</span>
              </div>
              <div className="row">
                {!hasReviewTargetConfigured ? (
                  <button className="btn primary" onClick={() => setSettingsTab('providers')}>
                    {t('workbench:workbench.configureProvider')}
                  </button>
                ) : (
                  <button
                    className="btn primary"
                    disabled={
                      isCodebase
                        ? !reviewRepos.length ||
                          (!anyRepoTreeLoading && totalSelectedRepoFiles === 0) ||
                          busyReviewStart ||
                          closing
                        : !fileCount || busyReviewStart || closing
                    }
                    onClick={() => void startReview()}
                  >
                    {busyReviewStart ? <span className="spinner sm" /> : <Sparkles size={14} />}
                    {busyReviewStart
                      ? t('workbench:workbench.preparingReview')
                      : t('workbench:workbench.startReview')}
                  </button>
                )}
              </div>
            </div>
          </div>

          {!isCodebase ? (
            <div className="workflow-steps" aria-label={t('workbench:workbench.workflowAria')}>
              <span className={`workflow-step ${fileCount > 0 ? 'done' : 'now'}`}>
                <span className="step-num">{fileCount > 0 ? <Check size={10} /> : '1'}</span>
                {t('workbench:workbench.stepStage')}
              </span>
              <span className="workflow-line" />
              <span className={`workflow-step ${fileCount > 0 ? 'now' : ''}`}>
                <span className="step-num">2</span>
                {t('workbench:workbench.stepReview')}
              </span>
              <span className="workflow-line" />
              <span className="workflow-step">
                <span className="step-num">3</span>
                {t('workbench:workbench.stepCommit')}
              </span>
            </div>
          ) : (
            <div className="workflow-steps" aria-label={t('workbench:workbench.workflowCodebaseAria')}>
              <span className={`workflow-step ${reviewRepos.length > 0 ? 'done' : 'now'}`}>
                <span className="step-num">{reviewRepos.length > 0 ? <Check size={10} /> : '1'}</span>
                {t('workbench:workbench.stepPickScope')}
              </span>
              <span className="workflow-line" />
              <span className={`workflow-step ${reviewRepos.length > 0 ? 'now' : ''}`}>
                <span className="step-num">2</span>
                {t('workbench:workbench.stepCodeReview')}
              </span>
              <span className="workflow-line" />
              <span className="workflow-step">
                <span className="step-num">3</span>
                {t('workbench:workbench.stepInspectReport')}
              </span>
            </div>
          )}
        </div>
      </div>
    );
  };

  const renderCommitReadyView = () => (
    <div className="report-empty is-ready-view commit-ready-view">
      <div className="ready-wrap">
        <div className="ready-hero">
          <span className="ready-mark">
            <History size={20} />
          </span>
          <h1>{t('workbench:workbench.commitReadyTitle')}</h1>
          <span className="spacer" />
          <button
            type="button"
            className="btn small ghost"
            title={t('workbench:workbench.exitCommitsTitle')}
            onClick={clearReviewCommits}
          >
            <X size={12} />
            {t('workbench:workbench.returnToStaged')}
          </button>
        </div>

        <div className="ready-card">
          <div className="ready-card-sec">
            <div className="ready-sec-label">
              <span>{t('workbench:workbench.selectedCommits')}</span>
              <span className="tabular">
                {t('common:counts.repos', { count: reviewCommits.length })}
                {reviewCommits.length > 0 &&
                  reviewCommits.every((sel) => Boolean(commitFilesMap[`${sel.repoId}:${sel.commitOid}`])) && (
                    <>
                      {' '}
                      ·{' '}
                      {t('common:counts.files', {
                        count: reviewCommits.reduce(
                          (sum, sel) => sum + (commitFilesMap[`${sel.repoId}:${sel.commitOid}`]?.length ?? 0),
                          0,
                        ),
                      })}
                    </>
                  )}
              </span>
            </div>
            <div className="commit-target-list">
              {reviewCommits.map((sel) => {
                const key = `${sel.repoId}:${sel.commitOid}`;
                const files = commitFilesMap[key];
                return (
                  <div className="commit-target-card" key={key}>
                    <div className="commit-target-head">
                      <span className="pill accent mono">
                        {sel.repoName}@{sel.commitOid.slice(0, 8)}
                      </span>
                      <span className="commit-target-subject" title={sel.subject}>
                        {sel.subject}
                      </span>
                      <button
                        className="icon-btn xs"
                        title={t('workbench:workbench.removeRepoCommitTitle')}
                        aria-label={t('workbench:workbench.removeRepoCommitAria', {
                          name: sel.repoName,
                        })}
                        onClick={() => removeReviewCommit(sel.repoId)}
                      >
                        <X size={12} />
                      </button>
                    </div>
                    <div className="commit-target-sub">
                      <span>{sel.author}</span>
                      <span>·</span>
                      <span className="mono">{dateTime(sel.time)}</span>
                      {files && (
                        <>
                          <span>·</span>
                          <span className="tabular">
                            {t('workbench:report.changedFilesCount', { count: files.length })}
                          </span>
                        </>
                      )}
                    </div>
                    {files &&
                      files.length > 0 &&
                      (() => {
                        const visibleFiles = files.slice(0, 12);
                        const labels = formatScopeChipLabels(
                          visibleFiles.map((file) => ({ path: file.displayPath })),
                        );
                        return (
                          <ScrollArea viewportClassName="scope-chips">
                            {visibleFiles.map((file, idx) => (
                              <button
                                key={file.pathKey}
                                className="scope-chip"
                                data-preview-trigger
                                title={file.displayPath}
                                onClick={() =>
                                  openPreview({
                                    kind: 'commit',
                                    repoId: sel.repoId,
                                    commitOid: sel.commitOid,
                                    pathKey: file.pathKey,
                                    title: `${file.displayPath} · ${sel.commitOid.slice(0, 8)}`,
                                    position: 'drawer',
                                    origin: 'left',
                                  })
                                }
                              >
                                <span className={`file-status ${file.change}`}>
                                  {file.change[0].toUpperCase()}
                                </span>
                                <span className="scope-chip-name">{labels[idx].name}</span>
                                {labels[idx].hint && (
                                  <span className="scope-chip-hint">{labels[idx].hint}</span>
                                )}
                              </button>
                            ))}
                            {files.length > 12 && (
                              <span className="pill">
                                {t('common:counts.moreFiles', { count: files.length - 12 })}
                              </span>
                            )}
                          </ScrollArea>
                        );
                      })()}
                    {files && files.length === 0 && (
                      <p className="muted">{t('workbench:workbench.emptyCommitDiff')}</p>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          {renderMultiModelQueueSection()}

          <div className="ready-foot">
            <div className="ready-engine-info">
              <span>{readyEngineSummary}</span>
            </div>
            <div className="row">
              {!hasReviewTargetConfigured ? (
                <button className="btn primary" onClick={() => setSettingsTab('providers')}>
                  {t('workbench:workbench.configureProvider')}
                </button>
              ) : (
                <button
                  className="btn primary"
                  disabled={!reviewCommits.length || busyReviewStart || closing}
                  onClick={() => void startReview()}
                >
                  {busyReviewStart ? <span className="spinner sm" /> : <Sparkles size={14} />}
                  {busyReviewStart
                    ? t('workbench:workbench.preparingReview')
                    : t('workbench:workbench.startReview')}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );

  const renderRunningTaskBody = (
    targetTask: Task,
    targetUsage: ReturnType<typeof normalizeUsage>,
    targetStartedAt: number | null,
  ) =>
    targetTask.orchestration ? (
      <BuiltInMultiAgentView
        title={
          selectedSkill
            ? t('workbench:agent.title', { name: selectedSkill.name })
            : t('workbench:workbench.defaultBuiltinSkill')
        }
        scopeLabel={
          commitMode
            ? t('workbench:agent.scopeCommit')
            : repoMode
              ? t('workbench:agent.scopeAll')
              : t('workbench:agent.scopeStaged')
        }
        progress={targetTask.progress}
        orchestration={targetTask.orchestration}
        preview={targetTask.preview}
        usage={targetUsage}
        toolCalls={targetTask.toolCalls}
        model={targetTask.model || activeModel || undefined}
      />
    ) : (
      <div className="review-running">
        <div className="stream-banner">
          <div className="stream-banner-top">
            <span className="spinner sm" />
            <strong>
              {commitMode
                ? t('workbench:workbench.runningCommitsBanner')
                : repoMode
                  ? t('workbench:workbench.runningCodebaseBanner')
                  : t('workbench:workbench.runningStagedBanner')}
            </strong>
            <span className="spacer" />
            <span className="muted">
              {targetTask.progress ?? t('workbench:workbench.runningProgressFallback')}
            </span>
            {targetStartedAt !== null && <ElapsedTimer startedAt={targetStartedAt} className="muted" />}
            {targetUsage && (
              <TokenUsagePill
                usage={targetUsage}
                toolCalls={targetTask.toolCalls}
                model={targetTask.model || activeModel || undefined}
                prefix={t('common:usage.consumedPrefix')}
                live
              />
            )}
          </div>
          <div className="indeterminate" />
        </div>
        {targetTask.preview ? (
          <Markdown text={targetTask.preview} streaming />
        ) : (
          <div className="review-loading-lines">
            <span />
            <span />
            <span />
          </div>
        )}
      </div>
    );

  const sidebarStatusSummary = (() => {
    const resolved = resolveSidebarStatusSummary({
      activeWorkspaceId: activeId,
      collapsed: ui.collapsed,
      sidebar: ui.sidebar,
      hasGitRepos,
      stagedCount: fileCount,
      unstagedCount,
      repoCount: effectiveRepos.length,
      reportCount,
    });
    if (!resolved) return null;
    if (resolved.kind === 'files') {
      return {
        icon: <Files size={12} aria-hidden="true" />,
        text: t('workbench:explorer.footerHint', {
          mod: platform === 'darwin' ? '⌘' : 'Ctrl',
        }),
      };
    }
    if (resolved.kind === 'commit') {
      return {
        icon: <GitCommitHorizontal size={12} aria-hidden="true" />,
        text: t('workbench:rail.stagedSummary', {
          staged: resolved.staged,
          unstaged: resolved.unstaged,
        }),
      };
    }
    if (resolved.kind === 'history') {
      return {
        icon: <History size={12} aria-hidden="true" />,
        text: t('common:counts.repos', { count: resolved.repoCount }),
      };
    }
    return {
      icon: <BookOpen size={12} aria-hidden="true" />,
      text: t('common:counts.reports', { count: resolved.reportCount }),
    };
  })();

  return (
    <div
      className={`app platform-${platform}${fullScreen ? ' is-fullscreen' : ''}`}
      onClick={(event) => {
        if (
          preview &&
          !(event.target as HTMLElement).closest('.diff-float, [data-preview-trigger], dialog, .toast-stack')
        )
          closePreview();
      }}
    >
      <header className="titlebar" data-tauri-drag-region>
        {showTitlebarBrand(platform) && (
          <>
            <div className="brand" data-tauri-drag-region>
              <span className="brand-icon" data-tauri-drag-region>
                <CollateLogo size={20} variant="mark" />
              </span>
              <span data-tauri-drag-region>Collate</span>
            </div>
            <div className="title-divider" />
          </>
        )}
        <WorkspaceSwitcher
          workspaces={workspaces}
          activeId={activeId}
          openedWorkspaces={openedWorkspaces}
          windowLabel={windowLabel}
          platform={platform}
          activeTrusted={activeWorkspaceTrusted}
          canToggleTrust={hasGitRepos}
          onSelect={(v) => {
            const store = useApp.getState();
            void store.activate(v).catch(store.setError);
          }}
          onAdd={() => {
            const store = useApp.getState();
            void store.open().catch(store.setError);
          }}
          onForget={(id) => {
            const store = useApp.getState();
            void store.forgetWorkspace(id).catch(store.setError);
          }}
          onPin={(id) => {
            const store = useApp.getState();
            void store.pinWorkspace(id).catch(store.setError);
          }}
          onToggleTrust={(workspaceId, nextTrusted) => {
            const store = useApp.getState();
            void store.setWorkspaceTrust(workspaceId, nextTrusted).catch(store.setError);
          }}
          onReveal={(id) => {
            const store = useApp.getState();
            void store.revealWorkspace(id).catch(store.setError);
          }}
        />
        <button
          type="button"
          className="icon-btn"
          title={t('workbench:workspace.add')}
          aria-label={t('workbench:workspace.add')}
          onClick={() => {
            const store = useApp.getState();
            void store.open().catch(store.setError);
          }}
        >
          <Plus size={15} />
        </button>
        <span
          className="title-path"
          data-tauri-drag-region
          title={fullPath(activeWorkspace?.rootDisplayPath, platform)}
        >
          {fullPath(activeWorkspace?.rootDisplayPath, platform) || t('workbench:workspace.unopened')}
        </span>
        {activeWorkspace && (
          <button
            type="button"
            className="icon-btn title-reveal-btn"
            title={
              platform === 'darwin'
                ? t('workbench:workspace.revealCurrentMac')
                : t('workbench:workspace.revealCurrentOther')
            }
            aria-label={t('workbench:workspace.revealCurrentAria')}
            onClick={() => {
              const store = useApp.getState();
              void store.revealWorkspace(activeWorkspace.id).catch(store.setError);
            }}
          >
            <FolderOpen size={14} />
          </button>
        )}
        <div className="title-actions">
          <button
            className="theme-pill"
            aria-label={t('common:theme.switchLabel')}
            title={t('common:theme.switchLabel')}
            onClick={() => useApp.getState().setTheme()}
          >
            {theme === 'dark' ? (
              <>
                <Sun size={13} />
                <span>{t('common:theme.shortLight')}</span>
              </>
            ) : (
              <>
                <Moon size={13} />
                <span>{t('common:theme.shortDark')}</span>
              </>
            )}
          </button>
          <button
            className="icon-btn"
            data-testid="open-settings-btn"
            aria-label={t('workbench:rail.settings')}
            title={t('workbench:rail.settings')}
            onClick={() => setSettingsTab('skills')}
          >
            <Settings2 size={15} />
          </button>
        </div>
        {platform !== 'darwin' && (
          <div className="window-controls">
            <button
              type="button"
              aria-label={t('workbench:window.minimize')}
              title={t('workbench:window.minimize')}
              onClick={() => void window.collate.window.minimize({})}
            >
              <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
                <path d="M1 5.5h8" fill="none" stroke="currentColor" strokeWidth="1.1" />
              </svg>
            </button>
            <button
              type="button"
              aria-label={maximized ? t('workbench:window.restore') : t('workbench:window.maximize')}
              title={maximized ? t('workbench:window.restore') : t('workbench:window.maximize')}
              onClick={() => void window.collate.window.toggleMaximize({})}
            >
              {maximized ? (
                <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
                  <rect
                    x="0.55"
                    y="2.55"
                    width="6.4"
                    height="6.4"
                    rx="1"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.1"
                  />
                  <path
                    d="M2.7 2.5V1.6a1 1 0 0 1 1-1h4.3a1 1 0 0 1 1 1v4.3a1 1 0 0 1-1 1h-.9"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.1"
                  />
                </svg>
              ) : (
                <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
                  <rect
                    x="0.55"
                    y="0.55"
                    width="8.9"
                    height="8.9"
                    rx="1.1"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.1"
                  />
                </svg>
              )}
            </button>
            <button
              type="button"
              className="close"
              aria-label={t('workbench:window.close')}
              title={t('workbench:window.close')}
              onClick={() => void window.collate.window.close({})}
            >
              <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
                <path
                  d="M1.1 1.1l7.8 7.8M8.9 1.1L1.1 8.9"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.1"
                />
              </svg>
            </button>
          </div>
        )}
      </header>

      <div
        ref={shellRef}
        className={`shell ${ui.collapsed ? 'hidden' : ''}`}
        style={{ '--left-w': `${leftWidth}px` } as React.CSSProperties}
      >
        <nav ref={railRef} className="rail has-indicator" aria-label={t('workbench:rail.panelsAria')}>
          <span ref={railPillRef} className="rail-pill" aria-hidden="true" />
          <span ref={railBarRef} className="rail-bar" aria-hidden="true" />
          <button
            data-rail-tab="files"
            className={ui.sidebar === 'files' && !ui.collapsed ? 'on' : ''}
            title={t('workbench:rail.files')}
            aria-label={t('workbench:rail.filesPanelAria')}
            onClick={() => switchTab('files')}
          >
            <Files size={18} />
          </button>
          <button
            data-rail-tab="commit"
            className={[ui.sidebar === 'commit' && !ui.collapsed ? 'on' : '', !hasGitRepos ? 'is-dimmed' : '']
              .filter(Boolean)
              .join(' ')}
            title={t('workbench:rail.commit')}
            aria-label={t('workbench:rail.commitPanelAria')}
            onClick={() => switchTab('commit')}
          >
            <GitCommitHorizontal size={18} />
            {hasGitRepos && fileCount > 0 && <span className="badge">{fileCount}</span>}
          </button>
          <button
            data-rail-tab="history"
            className={[
              ui.sidebar === 'history' && !ui.collapsed ? 'on' : '',
              !hasGitRepos ? 'is-dimmed' : '',
            ]
              .filter(Boolean)
              .join(' ')}
            title={t('workbench:rail.history')}
            aria-label={t('workbench:rail.historyPanelAria')}
            onClick={() => switchTab('history')}
          >
            <History size={18} />
          </button>
          <button
            data-rail-tab="reports"
            className={ui.sidebar === 'reports' && !ui.collapsed ? 'on' : ''}
            title={t('workbench:rail.reports')}
            aria-label={t('workbench:rail.reportsPanelAria')}
            onClick={() => switchTab('reports')}
          >
            <BookOpen size={18} />
          </button>
          <span className="spacer" />
          <button
            title={ui.collapsed ? t('workbench:rail.expandSidebar') : t('workbench:rail.collapseSidebar')}
            aria-label={
              ui.collapsed ? t('workbench:rail.expandSidebar') : t('workbench:rail.collapseSidebar')
            }
            onClick={() => useApp.getState().setUi({ collapsed: !ui.collapsed })}
          >
            <PanelLeft size={16} />
          </button>
        </nav>

        <aside
          ref={panelRef}
          className={`panel ${ui.collapsed ? 'collapsed' : ''}`}
          inert={ui.collapsed}
          aria-label={t('workbench:rail.contentAria')}
        >
          <div ref={panelInnerRef} className="panel-inner">
            <header className="panel-heading">
              <h2>
                {ui.sidebar === 'files'
                  ? t('workbench:rail.files')
                  : ui.sidebar === 'commit'
                    ? t('workbench:rail.commit')
                    : ui.sidebar === 'history'
                      ? t('workbench:rail.history')
                      : t('workbench:rail.reports')}
                {(ui.sidebar === 'commit' || ui.sidebar === 'history') && hasGitRepos && (
                  <>
                    {' '}
                    <span className="count">
                      {ui.sidebar === 'commit' ? fileCount : effectiveRepos.length}
                    </span>
                  </>
                )}
              </h2>
              <span className="spacer" />
              <div className="panel-heading-acts">
                {ui.sidebar === 'files' && activeId && (
                  <>
                    <button
                      type="button"
                      className={`icon-btn ${ui.showIgnored ? 'toggled' : ''}`}
                      title={
                        ui.showIgnored
                          ? t('workbench:explorer.hideIgnored')
                          : t('workbench:explorer.showIgnored')
                      }
                      aria-label={
                        ui.showIgnored
                          ? t('workbench:explorer.hideIgnored')
                          : t('workbench:explorer.showIgnored')
                      }
                      aria-pressed={ui.showIgnored}
                      onClick={() => useApp.getState().setUi({ showIgnored: !ui.showIgnored })}
                    >
                      {ui.showIgnored ? <Eye size={14} /> : <EyeOff size={14} />}
                    </button>
                    <button
                      type="button"
                      className="icon-btn"
                      title={t('workbench:explorer.collapseAll')}
                      aria-label={t('workbench:explorer.collapseAll')}
                      disabled={!explorerHasExpanded}
                      onClick={() => setExplorerCollapseToken((n) => n + 1)}
                    >
                      <ChevronsDownUp size={14} />
                    </button>
                  </>
                )}
                <button
                  type="button"
                  className="icon-btn"
                  title={panelRefreshLabel}
                  aria-label={panelRefreshLabel}
                  disabled={!activeId || panelRefreshing}
                  onClick={() => void refreshSidebarPanel()}
                >
                  <RefreshCw size={14} className={panelRefreshing ? 'spin' : ''} />
                </button>
              </div>
            </header>

            {ui.sidebar === 'files' && activeId && (
              <div className="panel-filter">
                <div className="filter-box">
                  <Search size={12} />
                  <input
                    value={explorerQuery}
                    placeholder={t('workbench:explorer.searchPlaceholder')}
                    aria-label={t('workbench:explorer.searchAria')}
                    onChange={(event) => setExplorerQuery(event.target.value)}
                  />
                  {explorerQuery && (
                    <button
                      className="icon-btn xs"
                      aria-label={t('workbench:rail.clearFilter')}
                      onClick={() => setExplorerQuery('')}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              </div>
            )}

            {ui.sidebar === 'commit' && hasGitRepos && (
              <div className="panel-filter">
                <div className="filter-box">
                  <Search size={12} />
                  <input
                    value={query}
                    placeholder={t('workbench:rail.filterFilesPlaceholder')}
                    aria-label={t('workbench:rail.filterFilesAria')}
                    onChange={(event) => setQuery(event.target.value)}
                  />
                  {query && (
                    <button
                      className="icon-btn xs"
                      aria-label={t('workbench:rail.clearFilter')}
                      onClick={() => setQuery('')}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              </div>
            )}

            <ScrollArea
              layout="fill"
              axis={
                (ui.sidebar === 'history' && hasGitRepos) || (ui.sidebar === 'files' && Boolean(activeId))
                  ? 'none'
                  : 'y'
              }
              visibility="subtle"
              topShadow={
                !(ui.sidebar === 'history' && hasGitRepos) && !(ui.sidebar === 'files' && Boolean(activeId))
              }
              viewportRef={panelScrollRef}
              viewportClassName={`panel-scroll${(ui.sidebar === 'history' && hasGitRepos) || (ui.sidebar === 'files' && Boolean(activeId)) ? ' is-paneview' : ''}`}
            >
              {ui.sidebar === 'files' && activeId && activeWorkspace && (
                <FileExplorer
                  workspaceId={activeId}
                  workspaceName={activeWorkspace.displayName}
                  workspaceRoot={activeWorkspace.rootDisplayPath}
                  gitAvailable={gitAvailable}
                  repositories={effectiveRepos}
                  reposLoading={reposLoading}
                  reposLoaded={activeReposLoaded}
                  statuses={statuses}
                  platform={platform}
                  showIgnored={ui.showIgnored}
                  query={explorerQuery}
                  preview={preview}
                  reviewRepos={reviewRepos}
                  refreshToken={filesRefreshToken}
                  collapseAllToken={explorerCollapseToken}
                  open={openPreview}
                  closePreview={closePreview}
                  onAddScopeTargets={addScopeTargetsToReview}
                  onRemoveScopeTargets={removeScopeTargetsFromReview}
                  onOpenScopeReady={openScopeReadyFromExplorer}
                  onHasExpandedChange={setExplorerHasExpanded}
                />
              )}
              {ui.sidebar === 'files' && !activeId && (
                <div className="side-empty">{t('workbench:workspace.unopened')}</div>
              )}
              {ui.sidebar === 'commit' && (
                <>
                  {effectiveRepos.map((repository) => (
                    <RepositoryChanges
                      key={repository.id}
                      repository={repository}
                      preview={preview}
                      query={query}
                      platform={platform}
                      open={openPreview}
                      closePreview={closePreview}
                      onSelectRepo={setActiveRepoId}
                      inReviewScope={reviewRepos.some((item) => item.repoId === repository.id)}
                      onAddRepoReview={addReviewRepo}
                      onRemoveRepoReview={removeReviewRepo}
                      onPushFailed={enqueuePushFail}
                      onPushSucceeded={clearPushFailForRepo}
                      onRequestReset={(repo, mode) => void handleRequestReset(repo, mode)}
                      onStagingChanged={handleStagingChanged}
                    />
                  ))}
                  {activeId &&
                    !hasGitRepos &&
                    (reposLoading && gitAvailable ? (
                      <div className="side-empty side-loading">
                        <span className="spinner sm" />
                        {t('workbench:rail.loadingRepos')}
                      </div>
                    ) : (
                      <div className="side-empty side-empty-stack">
                        <strong className="side-empty-title">
                          {gitAvailable
                            ? t('workbench:rail.noGitRepos')
                            : t('workbench:rail.gitNotDetectedTitle')}
                        </strong>
                        <p className="side-empty-desc">
                          {gitAvailable
                            ? t('workbench:rail.noGitReposCommitHint')
                            : t('workbench:rail.gitNotDetectedCommitHint')}
                        </p>
                        <div className="side-empty-actions">
                          <button type="button" className="btn small primary" onClick={openFilesSidebar}>
                            <Files size={12} />
                            {t('workbench:explorer.browseFilesBtn')}
                          </button>
                          {gitAvailable ? (
                            <button
                              type="button"
                              className="btn small ghost"
                              disabled={panelRefreshing}
                              onClick={() => void refreshSidebarPanel()}
                            >
                              <RefreshCw size={12} className={panelRefreshing ? 'spin' : ''} />
                              {t('workbench:rail.rescanReposBtn')}
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="btn small ghost"
                              onClick={() => setSettingsTab('environment')}
                            >
                              <Settings2 size={12} />
                              {t('workbench:rail.configureGitBtn')}
                            </button>
                          )}
                        </div>
                      </div>
                    ))}
                </>
              )}
              {ui.sidebar === 'history' && (
                <>
                  {hasGitRepos && (
                    <HistoryPaneView
                      workspaceId={activeId}
                      repositories={effectiveRepos}
                      activeRepoId={activeRepoId}
                      preview={preview}
                      open={openPreview}
                      closeOwned={closeHistory}
                      onSuppressPreview={closePreview}
                      reviewCommits={reviewCommits}
                      onAddReviewCommit={addReviewCommit}
                      refreshToken={historyRefreshToken}
                    />
                  )}
                  {activeId &&
                    !hasGitRepos &&
                    (reposLoading && gitAvailable ? (
                      <div className="side-empty side-loading">
                        <span className="spinner sm" />
                        {t('workbench:rail.loadingRepos')}
                      </div>
                    ) : (
                      <div className="side-empty side-empty-stack">
                        <strong className="side-empty-title">
                          {gitAvailable
                            ? t('workbench:rail.noGitRepos')
                            : t('workbench:rail.gitNotDetectedTitle')}
                        </strong>
                        <p className="side-empty-desc">
                          {gitAvailable
                            ? t('workbench:rail.noGitReposHistoryHint')
                            : t('workbench:rail.gitNotDetectedHistoryHint')}
                        </p>
                        <div className="side-empty-actions">
                          <button type="button" className="btn small primary" onClick={openFilesSidebar}>
                            <Files size={12} />
                            {t('workbench:explorer.browseFilesBtn')}
                          </button>
                          {gitAvailable ? (
                            <button
                              type="button"
                              className="btn small ghost"
                              disabled={panelRefreshing}
                              onClick={() => void refreshSidebarPanel()}
                            >
                              <RefreshCw size={12} className={panelRefreshing ? 'spin' : ''} />
                              {t('workbench:rail.rescanReposBtn')}
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="btn small ghost"
                              onClick={() => setSettingsTab('environment')}
                            >
                              <Settings2 size={12} />
                              {t('workbench:rail.configureGitBtn')}
                            </button>
                          )}
                        </div>
                      </div>
                    ))}
                </>
              )}
              {ui.sidebar === 'reports' && (
                <ReportHistory
                  workspaceId={activeId}
                  revision={tasks.map((t) => t.taskId + ':' + t.state).join('|')}
                  refreshToken={reportRefreshToken}
                  selectedId={report?.id ?? null}
                  runningReview={
                    running
                      ? {
                          progress: isMultiBatchRunning
                            ? t('workbench:workbench.batchProgressSummary', {
                                done: batchDoneCount,
                                total: displayBatchTasks.length,
                              })
                            : (task?.progress ?? undefined),
                          active: !report && (!isSettledBatchTaskView || activeBatchTaskRunning),
                          external: Boolean(task?.external),
                          onOpen: () => {
                            setSelectedReport(null);
                            setPreview(null);
                            if (runningBatchId && settledBatchIds.has(runningBatchId) && activeTasks[0]) {
                              setSelectedBatchTask({
                                workspaceId: activeId,
                                batchId: runningBatchId,
                                taskId: activeTasks[0].taskId,
                              });
                            } else {
                              setSelectedBatchTask(null);
                            }
                          },
                        }
                      : null
                  }
                  open={openPreview}
                  onDelete={deleteReport}
                  onDeleteBatch={deleteReports}
                />
              )}
            </ScrollArea>

            {ui.sidebar === 'commit' && hasGitRepos && (
              <CommitComposer
                repositories={effectiveRepos}
                activeRepoId={activeRepoId}
                onSelectRepo={setActiveRepoId}
                submit={submit}
                editRule={setRuleRepo}
                platform={platform}
                panelRef={panelInnerRef}
                panelScrollRef={panelScrollRef}
                composerHeight={ui.composerHeight}
                onComposerHeightChange={(composerHeight) => useApp.getState().setUi({ composerHeight })}
              />
            )}
          </div>
        </aside>

        <main ref={workbenchRef} className="workbench report-workbench">
          {!ready ? (
            <div className="empty">
              <span className="spinner" />
              {t('workbench:workbench.connectingCore')}
            </div>
          ) : !activeId ? (
            <ScrollArea layout="fill" viewportClassName="welcome">
              <div className="welcome-mark">
                <CollateLogo size={38} />
              </div>
              <h1>Collate</h1>
              <p>
                {workspaces.some((w) => !w.forgotten)
                  ? t('workbench:workspace.welcomeHint')
                  : t('workbench:workbench.welcomeTagline')}
              </p>
              <button
                className="btn primary"
                onClick={() => {
                  const store = useApp.getState();
                  void store.open().catch(store.setError);
                }}
              >
                <FolderOpen size={15} />
                {t('workbench:workspace.open')}
              </button>
              {workspaces.some((w) => !w.forgotten) && (
                <section className="welcome-recent" aria-label={t('workbench:workspace.recentTitle')}>
                  <header className="welcome-recent-head">{t('workbench:workspace.recentTitle')}</header>
                  <ScrollArea viewportClassName="welcome-recent-list">
                    {workspaces
                      .filter((w) => !w.forgotten)
                      .map((w) => {
                        const openedOwner = openedWorkspaces[w.id];
                        const openedElsewhere = Boolean(openedOwner && openedOwner !== windowLabel);
                        const displayPath = fullPath(w.rootDisplayPath, platform);
                        return (
                          <button
                            key={w.id}
                            type="button"
                            className="welcome-recent-item"
                            title={
                              openedElsewhere
                                ? t('workbench:workspace.openedInOtherWindowTitle')
                                : displayPath
                            }
                            onClick={() => {
                              const store = useApp.getState();
                              void store.activate(w.id).catch(store.setError);
                            }}
                          >
                            <FolderGit2 size={15} className="ws-trigger-ic" />
                            <span className="ws-pick-body">
                              <span className="ws-pick-head">
                                <span className="ws-pick-name">{w.displayName}</span>
                                {openedElsewhere && (
                                  <span className="ws-opened-badge">
                                    {t('workbench:workspace.openedInOtherWindow')}
                                  </span>
                                )}
                              </span>
                              <span className="ws-pick-path mono">{displayPath}</span>
                            </span>
                          </button>
                        );
                      })}
                  </ScrollArea>
                </section>
              )}
            </ScrollArea>
          ) : (
            <>
              <header className="review-toolbar">
                <div className="wb-status-group">
                  {((report && !isViewingSameBatchResume) ||
                    (isSettledBatchTaskView && !activeBatchTaskRunning && !running)) && (
                    <button
                      type="button"
                      className="icon-btn wb-back-btn"
                      aria-label={
                        running && !isViewingSameBatchResume
                          ? t('workbench:workbench.backToLiveReview')
                          : t('workbench:workbench.backToWorkbench')
                      }
                      title={
                        running && !isViewingSameBatchResume
                          ? t('workbench:workbench.backToLiveReviewTitle')
                          : t('workbench:workbench.backToWorkbenchTitle')
                      }
                      onClick={() => {
                        if (running && !isViewingSameBatchResume) {
                          setSelectedReport(null);
                          setSelectedBatchTask(null);
                          setPreview(null);
                        } else if (!report && settledBatchId) {
                          clearSettledBatch(activeId);
                        } else {
                          returnToWorkbenchReady();
                        }
                      }}
                    >
                      <ArrowLeft size={15} />
                    </button>
                  )}
                  <span className="wb-title">{t('workbench:workbench.title')}</span>
                </div>

                {batchToolbarTabs.length > 1 && (
                  <Segmented
                    className="batch-report-tabs"
                    role="tablist"
                    aria-label={t('workbench:workbench.batchTabsAria')}
                  >
                    {batchToolbarTabs.map((tab) => {
                      const isCurrent =
                        tab.kind === 'report'
                          ? tab.reportId === (reportId ?? report?.id)
                          : tab.task.taskId === activeBatchTask?.taskId;
                      const stateCls =
                        tab.state === 'failed'
                          ? ' is-failed'
                          : tab.state === 'cancelled'
                            ? ' is-cancelled'
                            : '';
                      return (
                        <button
                          key={tab.key}
                          type="button"
                          role="tab"
                          aria-selected={isCurrent}
                          className={`${isCurrent ? 'active' : ''}${stateCls}`.trim()}
                          title={
                            tab.kind === 'task' && tab.state === 'failed' && tab.task.error
                              ? `${tab.model} · ${formatAppError(tab.task.error, t)}`
                              : tab.model
                          }
                          onClick={() => {
                            if (isCurrent) return;
                            setPreview(null);
                            if (tab.kind === 'report') {
                              setSelectedBatchTask(null);
                              setSelectedReport({ workspaceId: activeId, reportId: tab.reportId });
                            } else if (activeSettledBatchId) {
                              setSelectedReport(null);
                              setSelectedBatchTask({
                                workspaceId: activeId,
                                batchId: activeSettledBatchId,
                                taskId: tab.task.taskId,
                              });
                            }
                          }}
                        >
                          {tab.state === 'running' ? (
                            <span className="spinner sm" />
                          ) : tab.state === 'failed' ? (
                            <AlertTriangle size={12} className="batch-ic bad" />
                          ) : tab.state === 'cancelled' ? (
                            <Square size={10} className="batch-ic muted" />
                          ) : null}
                          <span className="batch-report-tab-name mono">{tab.model}</span>
                        </button>
                      );
                    })}
                  </Segmented>
                )}

                <span className="spacer" />

                <div className="wb-controls">
                  {report ? (
                    <>
                      <button
                        className="icon-btn"
                        aria-label={t('workbench:workbench.copyReportAria')}
                        title={t('workbench:workbench.copyReportTitle')}
                        onClick={() => {
                          const store = useApp.getState();
                          void call(window.collate.app.copy({ text: report.rawMarkdown }))
                            .then(() => store.notify('success', t('workbench:workbench.copiedReportToast')))
                            .catch(store.setError);
                        }}
                      >
                        <Copy size={14} />
                      </button>
                      <button
                        className="icon-btn"
                        aria-label={t('workbench:workbench.exportReportAria')}
                        title={t('workbench:workbench.exportReportTitle')}
                        onClick={() =>
                          void call(window.collate.reports.export({ reportId: report.id })).catch(
                            useApp.getState().setError,
                          )
                        }
                      >
                        <Download size={14} />
                      </button>
                    </>
                  ) : isSettledBatchTaskView && activeBatchTask ? (
                    activeBatchTaskRunning ? (
                      activeBatchTask.external ? (
                        <span className="pill external-task-pill">
                          <span className="pill-dot pulse" aria-hidden="true" />
                          {t('workbench:workbench.externalProcessRunning')}
                        </span>
                      ) : (
                        <button
                          type="button"
                          className="btn review-button"
                          disabled={activeBatchTask.state === 'cancel_requested'}
                          onClick={() =>
                            void call(
                              window.collate.reviews.cancel({ taskId: activeBatchTask.taskId }),
                            ).catch(useApp.getState().setError)
                          }
                        >
                          <Square size={11} />
                          {activeBatchTask.state === 'cancel_requested'
                            ? t('workbench:workbench.stopping')
                            : t('workbench:workbench.stopThisModel')}
                        </button>
                      )
                    ) : null
                  ) : (
                    <>
                      <Select
                        variant="scope"
                        ariaLabel={t('workbench:workbench.skillSelectLabel')}
                        title={t('workbench:workbench.skillSelectLabel')}
                        value={selectedSkill ? selectedSkill.id : ''}
                        onChange={(v) => useApp.getState().setUi({ skillId: v })}
                        options={[
                          { value: '', label: t('workbench:workbench.defaultBuiltinSkill') },
                          {
                            value: BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
                            label: t('workbench:workbench.dependencySecuritySkill'),
                          },
                          ...skills.filter((s) => s.enabled).map((s) => ({ value: s.id, label: s.name })),
                        ]}
                      />
                      <ModelPicker
                        profiles={profiles}
                        profileId={profileId}
                        activeModel={activeModel}
                        multiSelectEnabled={multiModelEnabled}
                        selectedModels={activeSelections}
                        onSelect={(nextProfileId, nextModel) =>
                          useApp.getState().selectProfile(nextProfileId, nextModel)
                        }
                        onToggleMultiSelect={(enabled) => useApp.getState().setMultiModelEnabled(enabled)}
                        onToggleModel={handleToggleModel}
                        onConfigure={() => setSettingsTab('providers')}
                      />
                      {showToolbarAction &&
                        running &&
                        (isMultiBatchRunning ? (
                          <button
                            className="btn review-button"
                            disabled={displayBatchTasks
                              .filter((item) => ACTIVE_REVIEW_STATES.includes(item.state))
                              .every((item) => item.state === 'cancel_requested')}
                            onClick={() => void cancelAllBatchReviews()}
                          >
                            <span className="spinner sm" />
                            {displayBatchTasks
                              .filter((item) => ACTIVE_REVIEW_STATES.includes(item.state))
                              .every((item) => item.state === 'cancel_requested')
                              ? t('workbench:workbench.stopping')
                              : t('workbench:workbench.stopAllReviews')}
                          </button>
                        ) : task.external ? (
                          <span className="pill external-task-pill">
                            <span className="pill-dot pulse" aria-hidden="true" />
                            {t('workbench:workbench.externalProcessRunning')}
                          </span>
                        ) : (
                          <button
                            className="btn review-button"
                            disabled={task.state === 'cancel_requested'}
                            onClick={() =>
                              void call(window.collate.reviews.cancel({ taskId: task.taskId })).catch(
                                useApp.getState().setError,
                              )
                            }
                          >
                            <span className="spinner sm" />
                            {task.state === 'cancel_requested'
                              ? t('workbench:workbench.stopping')
                              : t('workbench:workbench.stopReview')}
                          </button>
                        ))}
                    </>
                  )}
                </div>
              </header>

              <ScrollArea
                layout="fill"
                viewportClassName="report-scroll"
                viewportRef={centerScroll}
                onScroll={(event) => {
                  const currentId = activeRenderedReportIdRef.current;
                  if (currentId) {
                    reportScrollTopRef.current.set(currentId, event.currentTarget.scrollTop);
                  }
                }}
              >
                {!running &&
                  readyCompletedReport &&
                  readyCompletedReport.workspaceId === activeId &&
                  readyCompletedReport.reportId !== report?.id && (
                    <div className="completed-review-banner" role="status">
                      <Check size={14} className="completed-banner-ic" />
                      <span>{t('workbench:workbench.reviewCompletedReadyBanner')}</span>
                      <span className="spacer" />
                      <button
                        type="button"
                        className="btn small primary"
                        onClick={() => {
                          const target = readyCompletedReport;
                          setReadyCompletedReport(null);
                          setSelectedBatchTask(null);
                          setPreview(null);
                          setSelectedReport(target);
                        }}
                      >
                        {t('workbench:workbench.viewNewReport')}
                      </button>
                      <button
                        type="button"
                        className="icon-btn xs"
                        aria-label={t('workbench:workbench.dismissBannerAria')}
                        onClick={() => setReadyCompletedReport(null)}
                      >
                        <X size={12} />
                      </button>
                    </div>
                  )}
                {isMultiBatchRunning && !report && focusedBatchTask ? (
                  <div className="batch-run-wrap">
                    <div
                      className="batch-run-strip"
                      role="tablist"
                      aria-label={t('workbench:workbench.batchRunningAria')}
                    >
                      {displayBatchTasks.map((item) => {
                        const isFocused = item.taskId === focusedBatchTask.taskId;
                        const itemActive = ACTIVE_REVIEW_STATES.includes(item.state);
                        const itemUsage = normalizeUsage(item.usage);
                        const itemStart =
                          item.orchestration?.startedAt ??
                          runningStartedAtMapRef.current.get(item.taskId) ??
                          null;
                        const finalDurationMs = !itemActive
                          ? typeof item.elapsedMs === 'number' && item.elapsedMs > 0
                            ? item.elapsedMs
                            : item.orchestration?.startedAt && item.orchestration?.updatedAt
                              ? Math.max(0, item.orchestration.updatedAt - item.orchestration.startedAt)
                              : null
                          : null;
                        const stateClass = itemActive
                          ? 'is-running'
                          : item.state === 'completed'
                            ? 'is-done'
                            : item.state === 'failed'
                              ? 'is-failed'
                              : 'is-cancelled';
                        return (
                          <button
                            key={item.taskId}
                            type="button"
                            role="tab"
                            aria-selected={isFocused}
                            className={`batch-run-card ${stateClass}${isFocused ? ' active' : ''}`}
                            onClick={() => setFocusedBatchTaskId(item.taskId)}
                          >
                            <div className="batch-card-top">
                              {itemActive ? (
                                <span className="spinner sm" />
                              ) : item.state === 'completed' ? (
                                <Check size={13} className="batch-ic ok" />
                              ) : item.state === 'failed' ? (
                                <AlertTriangle size={13} className="batch-ic bad" />
                              ) : (
                                <Square size={11} className="batch-ic muted" />
                              )}
                              <span className="batch-card-model mono" title={item.model || activeModel}>
                                {item.model || activeModel}
                              </span>
                              {itemActive && itemStart !== null ? (
                                <ElapsedTimer
                                  startedAt={itemStart}
                                  minNow={item.orchestration?.updatedAt}
                                  className="batch-card-time"
                                />
                              ) : finalDurationMs !== null ? (
                                <span className="batch-card-time tabular">
                                  {formatDuration(finalDurationMs)}
                                </span>
                              ) : null}
                            </div>
                            <div className="batch-card-sub">
                              <span
                                className={`batch-card-sub-text${
                                  item.state === 'completed' ? ' ok' : item.state === 'failed' ? ' bad' : ''
                                }`}
                              >
                                {item.state === 'completed'
                                  ? item.reportId
                                    ? t('workbench:workbench.batchCardDone')
                                    : item.sharedReportId
                                      ? t('workbench:workbench.batchCardDoneShared')
                                      : t('workbench:workbench.batchCardDoneNoReport')
                                  : item.state === 'failed'
                                    ? t(
                                        item.resumable
                                          ? 'workbench:workbench.batchCardFailed'
                                          : 'workbench:workbench.batchCardFailedRetry',
                                      )
                                    : item.state === 'cancelled'
                                      ? t(
                                          item.resumable
                                            ? 'workbench:workbench.batchCardCancelledResumable'
                                            : 'workbench:workbench.batchCardCancelled',
                                        )
                                      : (item.progress ?? t('workbench:workbench.runningProgressFallback'))}
                              </span>
                              {itemUsage && itemUsage.totalTokens > 0 && (
                                <span className="batch-card-tokens mono">
                                  {formatTokenCompact(itemUsage.totalTokens)}
                                </span>
                              )}
                            </div>
                          </button>
                        );
                      })}
                    </div>

                    {ACTIVE_REVIEW_STATES.includes(focusedBatchTask.state) ? (
                      <>
                        <div
                          className={`batch-focus-bar${focusedBatchTask.orchestration ? '' : ' is-stream'}`}
                        >
                          <span className="pill accent mono">{focusedBatchTask.model || activeModel}</span>
                          <span className="batch-focus-progress">
                            {focusedBatchTask.progress ?? t('workbench:workbench.runningProgressFallback')}
                          </span>
                          <span className="spacer" />
                          {focusedBatchTask.external ? (
                            <span className="pill external-task-pill">
                              <span className="pill-dot pulse" aria-hidden="true" />
                              {t('workbench:workbench.externalProcessRunning')}
                            </span>
                          ) : (
                            <button
                              type="button"
                              className="btn small ghost"
                              disabled={focusedBatchTask.state === 'cancel_requested'}
                              onClick={() =>
                                void call(
                                  window.collate.reviews.cancel({ taskId: focusedBatchTask.taskId }),
                                ).catch(useApp.getState().setError)
                              }
                            >
                              <Square size={11} />
                              {focusedBatchTask.state === 'cancel_requested'
                                ? t('workbench:workbench.stopping')
                                : t('workbench:workbench.stopThisModel')}
                            </button>
                          )}
                        </div>
                        {renderRunningTaskBody(focusedBatchTask, focusedLiveUsage, activeReviewStartedAt)}
                      </>
                    ) : focusedBatchTask.state === 'completed' && focusedBatchTask.reportId ? (
                      focusedEarlyReport ? (
                        <Report report={focusedEarlyReport} open={openPreview} />
                      ) : (
                        <div className="empty">
                          <span className="spinner" />
                        </div>
                      )
                    ) : focusedBatchTask.state === 'completed' ? (
                      (() => {
                        const sharedReportId = focusedBatchTask.sharedReportId ?? null;
                        const isShared = Boolean(sharedReportId);
                        const siblingWithReport = sharedReportId
                          ? displayBatchTasks.find(
                              (item) => item.state === 'completed' && item.reportId === sharedReportId,
                            )
                          : undefined;
                        const completedTitle = t(
                          isShared
                            ? 'workbench:workbench.batchModelCompletedSharedTitle'
                            : 'workbench:workbench.batchModelCompletedNoReportTitle',
                        );
                        const completedHint = t(
                          isShared
                            ? 'workbench:workbench.batchModelCompletedSharedHint'
                            : 'workbench:workbench.batchModelCompletedNoReportHint',
                        );
                        return (
                          <div className="batch-focus-state">
                            <div className="batch-cancelled-card">
                              <Check size={18} className="batch-ic ok" />
                              <p className="batch-cancelled-title">
                                {focusedBatchTask.model
                                  ? `${focusedBatchTask.model} · ${completedTitle}`
                                  : completedTitle}
                              </p>
                              <p className="report-empty-reason">{completedHint}</p>
                              {siblingWithReport && (
                                <div className="report-empty-actions">
                                  <button
                                    type="button"
                                    className="btn primary small"
                                    onClick={() => setFocusedBatchTaskId(siblingWithReport.taskId)}
                                  >
                                    {t('workbench:workbench.batchModelViewSharedReport')}
                                  </button>
                                </div>
                              )}
                            </div>
                          </div>
                        );
                      })()
                    ) : (
                      <div className="batch-focus-state">{renderInterruptedTaskCard(focusedBatchTask)}</div>
                    )}
                  </div>
                ) : isSettledBatchTaskView && activeBatchTask ? (
                  activeBatchTaskRunning ? (
                    renderRunningTaskBody(activeBatchTask, activeBatchTaskUsage, activeReviewStartedAt)
                  ) : (
                    <div className="batch-focus-state is-settled">
                      {renderInterruptedTaskCard(activeBatchTask)}
                    </div>
                  )
                ) : running && !report ? (
                  renderRunningTaskBody(task, liveUsage, activeReviewStartedAt)
                ) : commitMode && showCommitReady ? (
                  renderCommitReadyView()
                ) : repoMode && showRepoReady ? (
                  renderScopeReadyView('codebase')
                ) : report ? (
                  <>
                    {running && !isViewingSameBatchResume && (
                      <div className="live-review-banner" role="status">
                        <span className="spinner sm" />
                        <strong>{t('workbench:workbench.viewingHistoryWhileRunning')}</strong>
                        <span className="live-review-banner-progress">
                          {isMultiBatchRunning
                            ? t('workbench:workbench.batchProgressSummary', {
                                done: batchDoneCount,
                                total: displayBatchTasks.length,
                              })
                            : (task.progress ?? t('workbench:workbench.runningProgressFallback'))}
                        </span>
                        <span className="spacer" />
                        {activeReviewStartedAt !== null && (
                          <ElapsedTimer
                            startedAt={activeReviewStartedAt}
                            minNow={primaryActiveTask?.orchestration?.updatedAt}
                            className="muted"
                          />
                        )}
                        {!isMultiBatchRunning && liveUsage && (
                          <TokenUsagePill
                            usage={liveUsage}
                            toolCalls={task.toolCalls}
                            model={task.model || activeModel || undefined}
                            prefix={t('common:usage.consumedPrefix')}
                            live
                          />
                        )}
                        <button
                          type="button"
                          className="btn small primary"
                          onClick={() => {
                            setSelectedReport(null);
                            setPreview(null);
                            if (runningBatchId && settledBatchIds.has(runningBatchId) && activeTasks[0]) {
                              setSelectedBatchTask({
                                workspaceId: activeId,
                                batchId: runningBatchId,
                                taskId: activeTasks[0].taskId,
                              });
                            } else {
                              setSelectedBatchTask(null);
                            }
                          }}
                        >
                          {t('workbench:workbench.backToLiveReview')}
                        </button>
                      </div>
                    )}
                    {keptReports.map((item) => (
                      <Activity key={item.id} mode={item.id === report.id ? 'visible' : 'hidden'}>
                        <Report report={item} open={openPreview} />
                      </Activity>
                    ))}
                  </>
                ) : failure ? (
                  <div className="report-empty">
                    {renderInterruptedTaskCard(failure, { singleModel: true })}
                  </div>
                ) : commitMode ? (
                  renderCommitReadyView()
                ) : repoMode ? (
                  renderScopeReadyView('codebase')
                ) : (
                  renderScopeReadyView('staged')
                )}
              </ScrollArea>
            </>
          )}
        </main>

        <div
          ref={resizerRef}
          role="separator"
          aria-label={t('workbench:rail.leftResizerLabel')}
          aria-orientation="vertical"
          aria-valuenow={leftWidth}
          tabIndex={0}
          className="resizer"
          onPointerDown={resize}
          onDoubleClick={() => useApp.getState().setUi({ leftWidth: 332 })}
          onKeyDown={(event) => {
            if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
              event.preventDefault();
              useApp.getState().setUi({
                leftWidth: Math.max(256, Math.min(500, leftWidth + (event.key === 'ArrowRight' ? 12 : -12))),
              });
            }
          }}
        />
        <DiffDrawer target={preview} close={() => closePreview(true)} open={openPreview} />
      </div>

      <footer className="statusbar">
        <button
          type="button"
          className="sb-btn"
          onClick={() => setSettingsTab('environment')}
          title={
            capabilities?.git
              ? activeId && !knownHasGitRepos
                ? t('workbench:workbench.statusbarFolderTooltip', {
                    version: capabilities.git.version,
                  })
                : t('workbench:workbench.statusbarGitTooltip', {
                    version: capabilities.git.version,
                  })
              : capabilities?.gitError
                ? t('workbench:workbench.statusbarNoGitErrorTooltip', {
                    error: formatAppError(capabilities.gitError, i18n.t),
                  })
                : t('workbench:workbench.statusbarNoGitTooltip')
          }
        >
          <span
            className={`sb-dot ${capabilities?.git ? (activeId && !knownHasGitRepos ? 'neutral' : '') : 'off'}`}
          />
          {capabilities?.git
            ? activeId && !knownHasGitRepos
              ? t('workbench:workbench.folderModeStatus')
              : t('workbench:workbench.gitConnected')
            : t('workbench:workbench.gitUnavailableFolderStatus')}
        </button>
        {sidebarStatusSummary && (
          <>
            <span className="sb-sep" aria-hidden="true" />
            <span className="sb-summary" title={sidebarStatusSummary.text}>
              {sidebarStatusSummary.icon}
              <span>{sidebarStatusSummary.text}</span>
            </span>
          </>
        )}
        {hasBackgroundReview && (
          <span className="sb-right">
            <Play size={10} aria-hidden="true" />
            {t('workbench:workbench.backgroundReviewRunning')}
          </span>
        )}
      </footer>
      <ToastStack />
      <ConfirmDialogHost />
      {settingsTab && <Settings initialTab={settingsTab} close={() => setSettingsTab(null)} />}
      {ruleRepo && (
        <RuleEditor repoId={ruleRepo.id} name={ruleRepo.displayName} close={() => setRuleRepo(null)} />
      )}
      {resetTarget && (
        <ResetConfirmModal
          target={resetTarget}
          busy={resetBusy}
          onCancel={() => {
            resetSeqRef.current++;
            resetBusyRef.current = false;
            setResetBusy(false);
            setResetTarget(null);
          }}
          onConfirm={() => void handleConfirmReset()}
          onRefresh={() => void handleRefreshResetPlan()}
        />
      )}
      {activePushFail && (
        <PushFailModal
          context={activePushFail}
          busy={pushModalBusy}
          undoError={pushModalError}
          onRetry={() => void handlePushModalRetry()}
          onReset={() => void handlePushModalReset()}
          onCopyCommand={(command) => {
            const store = useApp.getState();
            void call(window.collate.app.copy({ text: command }))
              .then(() => store.notify('success', t('workbench:changes.copiedPushCommand')))
              .catch(store.setError);
          }}
          onClose={handlePushModalClose}
        />
      )}
    </div>
  );
}
