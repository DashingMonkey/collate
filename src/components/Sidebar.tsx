import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import {
  BookOpen,
  Check,
  ChevronRight,
  Copy,
  Download,
  GitBranch,
  History,
  Plus,
  ShieldCheck,
  Trash2,
  User,
  X,
} from 'lucide-react';
import { formatAppError } from '../../shared/i18n';
import type {
  CommitDetail,
  CommitReviewSelection,
  HistoryCommit,
  PreviewTarget,
  ReportSummary,
  Repository,
  SnapshotFile,
} from '../../shared/types';
import { i18n } from '../i18n';
import { confirmDialog } from './ConfirmDialog';
import { ScrollArea } from './ScrollArea';
import {
  MOTION_EASE,
  MOTION_EASE_GLIDE,
  REDUCED_FADE_MS,
  animatePopoverEnter,
  animatePopoverExit,
  beginResizeDrag,
  cancelAnimations,
  finishAnimations,
  motionDuration,
  parseClipBottomPx,
  prefersReducedMotion,
  safeAnimate,
  usePresence,
  wasRecentKeyboardInput,
} from '../motion';
import { call, dateTime, shortDateTime, useApp } from '../state';
import { formatTokenCompact, formatUsageSummaryTitle, reportToolCalls, reportUsage } from '../usage';
import { graphRows, type GraphRow } from '../graph';
import {
  HISTORY_AUTO_LOAD_LIMIT,
  applyMultiSelect,
  clampCommitPopoverTop,
  findHistorySashTarget,
  formatDuration,
  parseRefs,
  positionContextMenu,
  reportDurationMs,
  reportFileStats,
  reportKind,
  reportTargetSummary,
  reportTitle,
  resizeAdjacentPaneWeights,
  resolveHistoryExpandedRepos,
  shouldAutoLoadHistoryPage,
  shouldCloseAnchoredPopoverOnScroll,
  shouldSuppressPreviewOnClick,
  snapshotFileGlyph,
  splitDisplayPath,
  type ReportKind,
} from '../workbench';
import { Segmented } from './Segmented';

type Open = (target: PreviewTarget) => void;
const colors = [
  'var(--graph-0)',
  'var(--graph-1)',
  'var(--graph-2)',
  'var(--graph-3)',
  'var(--graph-4)',
  'var(--graph-5)',
];
const ROW_H = 32;
const NODE_Y = 16;

function Graph({ row, style }: { row: GraphRow; style?: React.CSSProperties }) {
  const x = (lane: number) => 8 + lane * 13;
  const width = row.width * 13 + 12;
  const cx = x(row.lane);
  const laneColor = colors[row.lane % colors.length];
  return (
    <svg className="graph-svg" width={width} style={style} aria-hidden="true">
      {row.through
        .filter((edge) => edge.to >= 0)
        .map((edge, i) => {
          const stroke = colors[edge.from % colors.length];
          if (edge.from === edge.to) {
            return (
              <line
                key={`t${i}`}
                x1={x(edge.from)}
                y1="0"
                x2={x(edge.to)}
                y2="100%"
                stroke={stroke}
                strokeWidth="1.6"
              />
            );
          }
          const x1 = x(edge.from);
          const x2 = x(edge.to);
          return (
            <g key={`t${i}`}>
              <path
                d={`M ${x1} 0 C ${x1} ${NODE_Y}, ${x2} ${NODE_Y}, ${x2} ${ROW_H}`}
                fill="none"
                stroke={stroke}
                strokeWidth="1.6"
              />
              <line x1={x2} y1={ROW_H} x2={x2} y2="100%" stroke={stroke} strokeWidth="1.6" />
            </g>
          );
        })}
      {row.incoming && <line x1={cx} y1="0" x2={cx} y2={NODE_Y} stroke={laneColor} strokeWidth="1.6" />}
      {row.parents.map((parent, i) => {
        const stroke = colors[parent % colors.length];
        if (parent === row.lane) {
          return (
            <line key={`p${i}`} x1={cx} y1={NODE_Y} x2={cx} y2="100%" stroke={stroke} strokeWidth="1.6" />
          );
        }
        const px = x(parent);
        return (
          <g key={`p${i}`}>
            <path
              d={`M ${cx} ${NODE_Y} C ${cx} ${NODE_Y + 10}, ${px} ${NODE_Y + 4}, ${px} ${ROW_H}`}
              fill="none"
              stroke={stroke}
              strokeWidth="1.6"
            />
            <line x1={px} y1={ROW_H} x2={px} y2="100%" stroke={stroke} strokeWidth="1.6" />
          </g>
        );
      })}
      <circle cx={cx} cy={NODE_Y} r="3.6" fill={laneColor} stroke="var(--sidebar)" strokeWidth="1.6" />
    </svg>
  );
}

/** 提取 git --stat 汇总行，insertions 绿色、deletions 红色（参考 dsh-git-panel）。 */
function renderStatSummary(stat?: string) {
  const line = String(stat || '')
    .split('\n')
    .map((l) => l.trim())
    .find((l) => /\d+\s+files?\s+changed/.test(l));
  if (!line) return null;
  const parts = line.split(/(\d+\s+insertions?\(\+\)|\d+\s+deletions?\(-\))/g).filter(Boolean);
  return parts.map((seg, i) => {
    if (/insertions?\(\+\)/.test(seg))
      return (
        <span key={i} className="cd-add">
          {seg}
        </span>
      );
    if (/deletions?\(-\)/.test(seg))
      return (
        <span key={i} className="cd-del">
          {seg}
        </span>
      );
    return <span key={i}>{seg}</span>;
  });
}

interface DetailEntry {
  loading: boolean;
  data?: CommitDetail;
  error?: string;
}

interface HoverState {
  commit: HistoryCommit;
  rect: { top: number; right: number; left: number };
}

interface ContextMenuState {
  commit: HistoryCommit;
  x: number;
  y: number;
}

interface ClosingCommit {
  headHeight: number;
  detailsHeight: number;
  fullHeight: number;
  startClipBottom: number;
  startOpacity: number;
  viaKeyboard: boolean;
  gen: number;
  filesSnapshot?: SnapshotFile[];
}

interface LiveRowSnapshot {
  rowTops: Map<string, number>;
  detailsState: Map<string, { visibleHeight: number; clipBottom: number; opacity: number }>;
  viaKeyboard: boolean;
}

/** 判断当前是否存在落在浮层内部的非折叠文本选区（拖选或双击选词后移出鼠标时保留浮层便于复制）。 */
function hasSelectionInside(container: HTMLElement | null): boolean {
  if (!container) return false;
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return false;
  const { anchorNode, focusNode } = sel;
  return Boolean(
    (anchorNode && container.contains(anchorNode)) || (focusNode && container.contains(focusNode)),
  );
}

/** 悬停提交详情浮层（参考 dsh-git-panel CommitDetailPop，适配 Collate 左侧栏向右侧弹出；单元素 GPU 跟行 + 平滑离场）。 */
function CommitDetailPopover({
  popRef,
  open,
  hover,
  detail,
  selectedCommitOid,
  onExited,
  onMouseEnter,
  onMouseLeave,
  onPointerDown,
  onCopyHash,
  onAddReview,
}: {
  popRef: RefObject<HTMLDivElement | null>;
  open: boolean;
  hover: HoverState;
  detail?: DetailEntry;
  selectedCommitOid?: string;
  onExited: () => void;
  onMouseEnter: () => void;
  onMouseLeave: (event: ReactMouseEvent<HTMLDivElement>) => void;
  onPointerDown: () => void;
  onCopyHash: (oid: string) => void;
  onAddReview?: (commit: HistoryCommit) => void;
}) {
  const { t } = useTranslation('workbench');
  const vw = window.innerWidth;
  const POP_W = Math.min(440, vw - 24);
  const GAP = 8;
  const left = Math.max(8, Math.min(hover.rect.right + GAP, vw - POP_W - 12));
  const fromRight = left >= hover.rect.right;
  const [top, setTop] = useState(() => clampCommitPopoverTop(hover.rect.top, 180, window.innerHeight));
  const enteredRef = useRef(false);
  const enterAnimRef = useRef<Animation | null>(null);
  const exitAnimRef = useRef<Animation | null>(null);
  const genRef = useRef(0);
  const lastPosRef = useRef({ left, top });

  useLayoutEffect(() => {
    const height = popRef.current?.offsetHeight || 180;
    const nextTop = clampCommitPopoverTop(hover.rect.top, height, window.innerHeight);
    setTop((prev) => (Math.abs(prev - nextTop) > 0.5 ? nextTop : prev));
  }, [hover.commit.oid, hover.rect.top, detail?.loading, detail?.data, detail?.error, popRef]);

  useLayoutEffect(() => {
    const pop = popRef.current;
    if (!pop) return;
    const myGen = ++genRef.current;
    const reduced = prefersReducedMotion();

    if (!open) {
      cancelAnimations([enterAnimRef.current, exitAnimRef.current]);
      enterAnimRef.current = null;
      const { left: lx, top: ly } = lastPosRef.current;
      const shiftX = fromRight ? -8 : 0;
      const anim = safeAnimate(
        pop,
        reduced
          ? [{ opacity: 1 }, { opacity: 0 }]
          : [
              { opacity: 1, transform: `translate3d(${lx}px, ${ly}px, 0) scale(1)` },
              { opacity: 0, transform: `translate3d(${lx + shiftX}px, ${ly}px, 0) scale(0.95)` },
            ],
        { duration: reduced ? REDUCED_FADE_MS : 160, easing: MOTION_EASE, fill: 'forwards' },
      );
      exitAnimRef.current = anim;
      if (!anim) {
        onExited();
      } else {
        void finishAnimations([anim]).then(() => {
          if (genRef.current === myGen) onExited();
        });
      }
      return;
    }

    // 仅取消可能进行中的退场动画；不打断首次入场淡入（异步提交详情加载调整 top 时避免闪烁）
    if (exitAnimRef.current) {
      cancelAnimations([exitAnimRef.current]);
      exitAnimRef.current = null;
    }
    lastPosRef.current = { left, top };

    if (!enteredRef.current) {
      enteredRef.current = true;
      pop.style.transition = 'none';
      pop.style.transform = `translate3d(${left}px, ${top}px, 0)`;
      const shiftX = fromRight ? -10 : 0;
      enterAnimRef.current = safeAnimate(
        pop,
        reduced
          ? [{ opacity: 0 }, { opacity: 1 }]
          : [
              { opacity: 0, transform: `translate3d(${left + shiftX}px, ${top}px, 0) scale(0.94)` },
              { opacity: 1, transform: `translate3d(${left}px, ${top}px, 0) scale(1)` },
            ],
        { duration: reduced ? REDUCED_FADE_MS : 210, easing: MOTION_EASE },
      );
    } else if (reduced) {
      pop.style.transition = 'none';
      pop.style.transform = `translate3d(${left}px, ${top}px, 0)`;
      safeAnimate(pop, [{ opacity: 0.55 }, { opacity: 1 }], {
        duration: REDUCED_FADE_MS,
        easing: 'ease',
      });
    } else {
      pop.style.transition = `transform 180ms ${MOTION_EASE_GLIDE}`;
      pop.style.transform = `translate3d(${left}px, ${top}px, 0)`;
    }
  }, [open, left, top, fromRight, popRef, onExited]);

  const data = detail?.data;
  const refs = parseRefs(data?.refs || hover.commit.refs);
  const refChips: React.ReactNode[] = [];
  if (refs.current)
    refChips.push(
      <span key="c" className="cd-ref cd-ref-cur">
        {refs.current}
      </span>,
    );
  refs.branches.forEach((b, i) =>
    refChips.push(
      <span key={`b${i}`} className="cd-ref cd-ref-local">
        {b}
      </span>,
    ),
  );
  refs.remotes.forEach((r, i) =>
    refChips.push(
      <span key={`r${i}`} className="cd-ref cd-ref-remote">
        {r}
      </span>,
    ),
  );
  refs.tags.forEach((t, i) =>
    refChips.push(
      <span key={`t${i}`} className="cd-ref cd-ref-tag">
        {t}
      </span>,
    ),
  );

  const msgLines = (data?.message || hover.commit.subject).replace(/\r\n/g, '\n').split('\n');
  while (msgLines.length > 1 && msgLines[msgLines.length - 1].trim() === '') msgLines.pop();
  const statSum = renderStatSummary(data?.stat);
  const isSelected = selectedCommitOid === hover.commit.oid;

  return createPortal(
    <div
      ref={popRef}
      className={`commit-pop js-motion${fromRight ? ' from-right' : ''}`}
      role="tooltip"
      inert={!open}
      style={{ left: 0, top: 0, width: POP_W }}
      onMouseEnter={onMouseEnter}
      onMouseLeave={onMouseLeave}
      onPointerDown={onPointerDown}
      onClick={(event) => event.stopPropagation()}
    >
      <div className="cd-sec cd-head">
        <span className="cd-person">
          <User size={13} />
        </span>
        <span className="cd-author" title={data?.email || ''}>
          {data?.author || hover.commit.author}
        </span>
        <span className="cd-date">{dateTime(data?.time || hover.commit.time)}</span>
      </div>

      <ScrollArea layout="grow" topShadow viewportClassName="cd-body">
        {!detail || detail.loading ? (
          <div className="cd-sec cd-loading">
            <span className="spinner sm" />
            {t('history.loadingDetail')}
          </div>
        ) : detail.error ? (
          <div className="cd-sec error-text">{detail.error}</div>
        ) : (
          <>
            <div className="cd-sec cd-msg">
              {msgLines.map((ln, idx) => {
                const bm = ln.match(/^(\s*)[-*]\s+(.*)$/);
                if (bm) {
                  return (
                    <div
                      key={idx}
                      className="cd-li"
                      style={{ paddingLeft: Math.min(24, bm[1].replace(/\t/g, '    ').length * 6) }}
                    >
                      <span className="cd-bullet">•</span>
                      <span className="cd-li-text">{bm[2]}</span>
                    </div>
                  );
                }
                if (ln.trim() === '') return <div key={idx} className="cd-blank" />;
                return (
                  <div key={idx} className="cd-line">
                    {ln}
                  </div>
                );
              })}
            </div>
            {statSum && <div className="cd-sec cd-sum">{statSum}</div>}
            {refChips.length > 0 && <div className="cd-sec cd-refs">{refChips}</div>}
          </>
        )}
      </ScrollArea>

      <div className="cd-sec cd-foot">
        <span className="cd-hash mono" title={hover.commit.oid}>
          {hover.commit.oid.slice(0, 10)}
        </span>
        <span className="spacer" />
        <button type="button" className="tool-chip" onClick={() => onCopyHash(hover.commit.oid)}>
          <Copy size={11} />
          {t('history.copyHash')}
        </button>
        {onAddReview && (
          <button
            type="button"
            className="tool-chip ai"
            disabled={isSelected}
            onClick={() => onAddReview(hover.commit)}
          >
            {isSelected ? <Check size={11} /> : <Plus size={11} />}
            {isSelected ? t('history.inReviewScope') : t('history.addToReviewScope')}
          </button>
        )}
      </div>
    </div>,
    document.body,
  );
}

function CommitContextMenu({
  open,
  menu,
  selectedCommitOid,
  close,
  onExited,
  onAddReview,
  onCopyHash,
  onCopySubject,
}: {
  open: boolean;
  menu: ContextMenuState;
  selectedCommitOid?: string;
  close: () => void;
  onExited: () => void;
  onAddReview?: (commit: HistoryCommit) => void;
  onCopyHash: (oid: string) => void;
  onCopySubject: (subject: string) => void;
}) {
  const { t } = useTranslation('workbench');
  const ref = useRef<HTMLDivElement>(null);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) close();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') close();
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open, close]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);
    if (open) {
      animsRef.current = animatePopoverEnter(el, { originX: 0, originY: -4, duration: 185 });
    } else {
      const anims = animatePopoverExit(el, { originX: 0, originY: -4, duration: 150 });
      animsRef.current = anims;
      if (anims.length === 0) {
        onExited();
      } else {
        void finishAnimations(anims).then(() => {
          if (genRef.current === myGen) onExited();
        });
      }
    }
  }, [open, onExited]);

  const pos = positionContextMenu(menu.x, menu.y, 204, 128);
  const isSameSelected = selectedCommitOid === menu.commit.oid;

  return createPortal(
    <div
      ref={ref}
      className="context-menu js-motion"
      role="menu"
      inert={!open}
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
      {onAddReview && (
        <button
          role="menuitem"
          disabled={isSameSelected}
          onClick={() => {
            onAddReview(menu.commit);
            close();
          }}
        >
          {isSameSelected ? <Check size={13} /> : <Plus size={13} />}
          {isSameSelected ? t('history.inReviewScope') : t('history.addToReviewScope')}
        </button>
      )}
      <div className="context-menu-sep" />
      <button
        role="menuitem"
        onClick={() => {
          onCopyHash(menu.commit.oid);
          close();
        }}
      >
        <Copy size={13} />
        {t('history.copyCommitHash')}
      </button>
      <button
        role="menuitem"
        onClick={() => {
          onCopySubject(menu.commit.subject);
          close();
        }}
      >
        <Copy size={13} />
        {t('history.copyCommitSubject')}
      </button>
    </div>,
    document.body,
  );
}

export function RepositoryHistory({
  repoId,
  name,
  preview = null,
  open,
  closeOwned,
  onSuppressPreview,
  compact = false,
  selectedCommitOid,
  onAddReviewCommit,
  collapsed: controlledCollapsed,
  onToggleCollapsed,
  paneMode = false,
  paneStyle,
  paneRef,
  refreshToken = 0,
}: {
  repoId: string;
  name: string;
  preview?: PreviewTarget | null;
  open: Open;
  closeOwned: (repo: string, oid?: string) => void;
  onSuppressPreview?: () => void;
  compact?: boolean;
  selectedCommitOid?: string;
  onAddReviewCommit?: (selection: CommitReviewSelection) => void;
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
  paneMode?: boolean;
  paneStyle?: React.CSSProperties;
  paneRef?: (el: HTMLElement | null) => void;
  refreshToken?: number;
}) {
  const { t } = useTranslation('workbench');
  const [internalCollapsed, setInternalCollapsed] = useState(compact),
    [scope, setScope] = useState<'current' | 'all'>('current'),
    [commits, setCommits] = useState<HistoryCommit[]>([]),
    [cursor, setCursor] = useState<string | null>(null),
    [expanded, setExpanded] = useState<Set<string>>(new Set()),
    [closing, setClosing] = useState<Record<string, ClosingCommit>>({}),
    [files, setFiles] = useState<Record<string, SnapshotFile[]>>({}),
    [loading, setLoading] = useState(false),
    [loadingMore, setLoadingMore] = useState(false),
    [appendError, setAppendError] = useState<{ message: string; expired: boolean } | null>(null),
    [hover, setHover] = useState<HoverState | null>(null),
    [lastHover, setLastHover] = useState<HoverState | null>(null),
    [menu, setMenu] = useState<ContextMenuState | null>(null),
    [lastMenu, setLastMenu] = useState<ContextMenuState | null>(null);
  const collapsed = controlledCollapsed ?? internalCollapsed;
  const [, bumpDetail] = useReducer((c: number) => c + 1, 0);
  const hoverPresence = usePresence(Boolean(hover), 200);
  const menuPresence = usePresence(Boolean(menu), 190);
  if (hover && hover !== lastHover) setLastHover(hover);
  if (menu && menu !== lastMenu) setLastMenu(menu);

  const generation = useRef(0);
  const detailCache = useRef<Map<string, DetailEntry>>(new Map());
  const sectionRef = useRef<HTMLElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const sentinelRef = useRef<HTMLDivElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const loadingMoreRef = useRef(false);
  const cursorRef = useRef<string | null>(cursor);
  cursorRef.current = cursor;
  const prevCollapsedRef = useRef(collapsed);
  const loadRef = useRef<(append?: boolean) => Promise<void>>(async () => {});
  const rowFlipPrevRef = useRef<{ map: Map<string, number>; ready: boolean }>({
    map: new Map(),
    ready: false,
  });
  const liveSnapshotRef = useRef<LiveRowSnapshot | null>(null);
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;
  const prevExpandedRef = useRef<Set<string>>(new Set());
  const prevClosingRef = useRef<Set<string>>(new Set());
  const prevCommitsRef = useRef<HistoryCommit[]>(commits);
  const prevLoadedFilesRef = useRef<Record<string, boolean>>({});
  const closingGenRef = useRef(0);
  const closingAnimsRef = useRef<Map<string, { gen: number; anims: Animation[] }>>(new Map());
  const hoverOidRef = useRef<string | null>(null);
  const pointerInPopRef = useRef(false);
  const interactingInPopRef = useRef(false);
  const showTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const branch = useApp((s) => s.statuses[repoId]?.branchName);
  const head = useApp((s) => s.statuses[repoId]?.expected.headOid);
  const operation = useApp((s) => s.operations[repoId]?.updatedAt);
  const rows = useMemo(() => graphRows(commits), [commits]);
  const width = Math.max(1, ...rows.map((r) => r.width)) * 13 + 18;

  const cancelTimers = () => {
    if (showTimerRef.current) {
      clearTimeout(showTimerRef.current);
      showTimerRef.current = null;
    }
    if (hideTimerRef.current) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  };
  const closeHover = () => {
    cancelTimers();
    hoverOidRef.current = null;
    pointerInPopRef.current = false;
    interactingInPopRef.current = false;
    setHover(null);
  };
  const scheduleHide = () => {
    if (showTimerRef.current) {
      clearTimeout(showTimerRef.current);
      showTimerRef.current = null;
    }
    if (interactingInPopRef.current || hasSelectionInside(popRef.current)) return;
    if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
    hideTimerRef.current = setTimeout(() => {
      if (pointerInPopRef.current || interactingInPopRef.current || hasSelectionInside(popRef.current)) {
        hideTimerRef.current = null;
        return;
      }
      hoverOidRef.current = null;
      setHover(null);
      hideTimerRef.current = null;
    }, 220);
  };
  const cancelHide = () => {
    if (hideTimerRef.current) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  };
  const handlePopMouseEnter = () => {
    pointerInPopRef.current = true;
    cancelTimers();
  };
  const handlePopMouseLeave = (event: ReactMouseEvent<HTMLDivElement>) => {
    pointerInPopRef.current = false;
    if (event.buttons === 0) {
      interactingInPopRef.current = false;
    }
    scheduleHide();
  };
  const handlePopPointerDown = () => {
    interactingInPopRef.current = true;
    cancelTimers();
  };

  useEffect(() => {
    return () => cancelTimers();
  }, []);

  // 仅在祖先滚动容器（如侧栏 .panel-scroll）或文档根滚动时关闭浮层；
  // 浮层自身内部滚动（滚轮、点击/拖动滚动条）及无关面板滚动绝不误关。
  useEffect(() => {
    if (!hover && !menu) return;
    const rootTargets: EventTarget[] = [window, document, document.documentElement, document.body];
    const onScroll = (event: Event) => {
      if (
        shouldCloseAnchoredPopoverOnScroll({
          target: event.target,
          anchorContainer: listRef.current ?? sectionRef.current,
          popoverElement: popRef.current,
          rootTargets,
        })
      ) {
        closeHover();
        setMenu(null);
      }
    };
    const onResize = () => {
      closeHover();
      setMenu(null);
    };
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', onResize);
    };
  }, [hover, menu]);

  // 悬停浮层展开时，支持内部点击/拖选文本与拖动滚动条，点击外部或按 Escape 立即关闭。
  useEffect(() => {
    if (!hover) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && popRef.current?.contains(target)) return;
      closeHover();
    };
    const finishPopInteraction = () => {
      if (!interactingInPopRef.current) return;
      interactingInPopRef.current = false;
      if (!pointerInPopRef.current && !hasSelectionInside(popRef.current)) {
        scheduleHide();
      }
    };
    const onPointerMove = (event: PointerEvent) => {
      if (interactingInPopRef.current && event.buttons === 0) {
        finishPopInteraction();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeHover();
    };
    document.addEventListener('pointerdown', onPointerDown);
    window.addEventListener('pointerup', finishPopInteraction);
    window.addEventListener('pointercancel', finishPopInteraction);
    window.addEventListener('mouseup', finishPopInteraction);
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('blur', finishPopInteraction);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      window.removeEventListener('pointerup', finishPopInteraction);
      window.removeEventListener('pointercancel', finishPopInteraction);
      window.removeEventListener('mouseup', finishPopInteraction);
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('blur', finishPopInteraction);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [hover]);

  const MAX_DETAIL_CACHE_ENTRIES = 200;

  function setDetailCache(oid: string, entry: DetailEntry) {
    const cache = detailCache.current;
    if (cache.has(oid)) cache.delete(oid);
    cache.set(oid, entry);
    while (cache.size > MAX_DETAIL_CACHE_ENTRIES) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }

  function ensureDetail(oid: string) {
    const existing = detailCache.current.get(oid);
    if (existing) {
      setDetailCache(oid, existing);
      return;
    }
    setDetailCache(oid, { loading: true });
    void call(window.collate.git.commitDetail({ repoId, commitOid: oid }))
      .then((data) => {
        setDetailCache(oid, { loading: false, data });
        if (hoverOidRef.current === oid) bumpDetail();
      })
      .catch((e) => {
        setDetailCache(oid, {
          loading: false,
          error: formatAppError(e, i18n.t),
        });
        if (hoverOidRef.current === oid) bumpDetail();
      });
  }

  function showDetail(commit: HistoryCommit, element: HTMLElement) {
    if (menu) return;
    cancelHide();
    if (hoverOidRef.current === commit.oid && hover) return;
    const rect = element.getBoundingClientRect();
    const snap = { top: rect.top, right: rect.right, left: rect.left };
    if (showTimerRef.current) clearTimeout(showTimerRef.current);
    const delay = hover ? 90 : 150;
    showTimerRef.current = setTimeout(() => {
      showTimerRef.current = null;
      hoverOidRef.current = commit.oid;
      setHover({ commit, rect: snap });
      ensureDetail(commit.oid);
    }, delay);
  }

  async function load(append = false) {
    if (append) {
      if (loadingMoreRef.current || !cursorRef.current) return;
      loadingMoreRef.current = true;
      setLoadingMore(true);
      setAppendError(null);
    } else {
      loadingMoreRef.current = false;
      setLoadingMore(false);
      setAppendError(null);
      setLoading(true);
    }
    const gen = append ? generation.current : ++generation.current;
    if (!append) detailCache.current.clear();
    try {
      const page = await call(
        window.collate.git.history({
          repoId,
          scope,
          cursor: append ? cursorRef.current : null,
          generation: gen,
        }),
      );
      if (gen !== generation.current) return;
      setCommits((c) => (append ? [...c, ...page.commits] : page.commits));
      setCursor(page.nextCursor);
    } catch (e) {
      if (gen !== generation.current) return;
      if (append) {
        const code =
          e && typeof e === 'object' && 'code' in e ? String((e as { code?: unknown }).code ?? '') : '';
        setAppendError({ message: formatAppError(e, i18n.t), expired: code === 'STATE_CHANGED' });
      } else {
        useApp.getState().setError(e);
      }
    } finally {
      if (gen === generation.current) {
        if (append) {
          loadingMoreRef.current = false;
          setLoadingMore(false);
        } else {
          setLoading(false);
        }
      }
    }
  }
  loadRef.current = load;

  const clearClosingAnims = () => {
    for (const entry of closingAnimsRef.current.values()) cancelAnimations(entry.anims);
    closingAnimsRef.current.clear();
  };

  useEffect(() => {
    return () => clearClosingAnims();
  }, []);

  useEffect(() => {
    if (!collapsed) void load();
    return () => {
      generation.current++;
      loadingMoreRef.current = false;
      setLoading(false);
      setLoadingMore(false);
    };
  }, [repoId, scope, head, operation, collapsed, refreshToken]);

  useEffect(() => {
    clearClosingAnims();
    setClosing((prev) => (Object.keys(prev).length ? {} : prev));
    setAppendError(null);
    rowFlipPrevRef.current = { map: new Map(), ready: false };
    liveSnapshotRef.current = null;
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [repoId, scope]);

  useEffect(() => {
    if (!collapsed) return;
    closeHover();
    setMenu(null);
    clearClosingAnims();
    setClosing((prev) => (Object.keys(prev).length ? {} : prev));
  }, [collapsed]);

  // 弹性分栏独立滚动容器内：接近底部时通过 IntersectionObserver 自动加载下一页，
  // 达到自动加载上限或发生异常时无缝降级为手动点击继续/重试，避免超长仓库无限堆积 SVG 节点。
  const autoLoadEnabled =
    paneMode &&
    !collapsed &&
    typeof IntersectionObserver !== 'undefined' &&
    shouldAutoLoadHistoryPage({
      hasCursor: Boolean(cursor),
      loading: loading || loadingMore,
      loadedCount: commits.length,
      hasError: Boolean(appendError),
    });

  useEffect(() => {
    if (!autoLoadEnabled) return;
    const root = scrollRef.current;
    const sentinel = sentinelRef.current;
    if (!root || !sentinel) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          void loadRef.current(true);
        }
      },
      { root, rootMargin: '0px 0px 180px 0px' },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [autoLoadEnabled, commits.length, cursor]);

  // 仓库分栏由折叠转为展开时的轻量 GPU 裁剪揭幕（零 height 重排）
  useLayoutEffect(() => {
    const wasCollapsed = prevCollapsedRef.current;
    prevCollapsedRef.current = collapsed;
    if (!paneMode || !wasCollapsed || collapsed) return;
    const body = bodyRef.current;
    if (!body) return;
    if (typeof body.getAnimations === 'function') cancelAnimations(body.getAnimations());
    if (prefersReducedMotion()) {
      safeAnimate(body, [{ opacity: 0 }, { opacity: 1 }], { duration: REDUCED_FADE_MS, easing: 'ease' });
      return;
    }
    const dur = motionDuration(210, wasRecentKeyboardInput());
    safeAnimate(body, [{ clipPath: 'inset(0px 0px 100% 0px)' }, { clipPath: 'inset(0px 0px 0px 0px)' }], {
      duration: dur,
      easing: MOTION_EASE,
    });
    safeAnimate(body, [{ opacity: 0.25 }, { opacity: 1 }], {
      duration: Math.round(dur * 0.72),
      easing: 'ease-out',
    });
  }, [paneMode, collapsed]);

  const captureLiveSnapshot = (viaKeyboard = false) => {
    const container = listRef.current ?? sectionRef.current;
    if (!container || collapsed) return;
    const containerTop = container.getBoundingClientRect().top;
    const rowTops = new Map<string, number>();
    const detailsState = new Map<string, { visibleHeight: number; clipBottom: number; opacity: number }>();

    container.querySelectorAll<HTMLElement>('[data-commit-row]').forEach((el) => {
      const key = el.dataset.commitRow;
      if (!key) return;
      // 直接读取包含在途动画的屏幕视觉 Y（相对提交列表容器测绘，免疫独立滚动偏移），确保快速连点折返时从当前帧无缝接管
      rowTops.set(key, el.getBoundingClientRect().top - containerTop);
      const details = el.querySelector<HTMLElement>('.commit-details');
      if (details) {
        const h = details.offsetHeight;
        const cs = window.getComputedStyle(details);
        const clipBottom = parseClipBottomPx(cs.clipPath, h);
        const opacity = Number.parseFloat(cs.opacity);
        detailsState.set(key, {
          visibleHeight: Math.max(0, h - clipBottom),
          clipBottom,
          opacity: Number.isFinite(opacity) ? opacity : 1,
        });
      }
    });

    liveSnapshotRef.current = { rowTops, detailsState, viaKeyboard };
  };

  // 历史提交行内对称展开/收回与异步文件加载重排（模式 h，纯 GPU transform / clip-path / opacity，无条数截断、分支线不断）
  useLayoutEffect(() => {
    const sec = listRef.current ?? sectionRef.current;
    if (collapsed || !sec) {
      clearClosingAnims();
      rowFlipPrevRef.current = { map: new Map(), ready: false };
      liveSnapshotRef.current = null;
      prevExpandedRef.current = new Set(expanded);
      prevClosingRef.current = new Set(Object.keys(closing));
      prevCommitsRef.current = commits;
      return;
    }

    const liveSnap = liveSnapshotRef.current;
    liveSnapshotRef.current = null;
    const viaKeyboard = liveSnap?.viaKeyboard ?? false;
    const reduced = prefersReducedMotion();

    const newlyOpened: string[] = [];
    const newlyLoaded: string[] = [];
    for (const oid of expanded) {
      if (!prevExpandedRef.current.has(oid)) {
        newlyOpened.push(oid);
      } else if (oid in files && !prevLoadedFilesRef.current[oid]) {
        newlyLoaded.push(oid);
      }
    }
    const newlyClosedWithoutAnim = [...prevExpandedRef.current].some((oid) => !expanded.has(oid));

    const newlyClosing: Array<[string, ClosingCommit]> = [];
    for (const [oid, entry] of Object.entries(closing)) {
      if (closingAnimsRef.current.get(oid)?.gen !== entry.gen) {
        newlyClosing.push([oid, entry]);
      }
    }

    const finishedClosing: string[] = [];
    for (const prevOid of prevClosingRef.current) {
      if (!(prevOid in closing)) finishedClosing.push(prevOid);
    }

    // 若本次渲染仅是收起动画自然结束后的 DOM 卸载（脱离文档流的绝对定位元素移除不会改变任何行布局），
    // 只同步清理对应 .graph-svg 的 forwards 裁剪动画并直接返回，绝不打断其他提交行在途的 FLIP 位移。
    const commitsChanged = prevCommitsRef.current !== commits;
    if (
      finishedClosing.length > 0 &&
      !commitsChanged &&
      newlyOpened.length === 0 &&
      newlyLoaded.length === 0 &&
      newlyClosing.length === 0 &&
      !newlyClosedWithoutAnim
    ) {
      const rowElsForCleanup = sec.querySelectorAll<HTMLElement>('[data-commit-row]');
      const byKey = new Map<string, HTMLElement>();
      rowElsForCleanup.forEach((el) => {
        const k = el.dataset.commitRow;
        if (k) byKey.set(k, el);
      });
      for (const oid of finishedClosing) {
        const tracked = closingAnimsRef.current.get(oid);
        if (tracked) {
          cancelAnimations(tracked.anims);
          closingAnimsRef.current.delete(oid);
        }
        const graph = byKey.get(oid)?.querySelector<SVGSVGElement>('.graph-svg');
        if (graph && typeof graph.getAnimations === 'function') cancelAnimations(graph.getAnimations());
      }
      prevClosingRef.current = new Set(Object.keys(closing));
      return;
    }

    const rowEls = sec.querySelectorAll<HTMLElement>('[data-commit-row]');
    rowEls.forEach((el) => {
      if (typeof el.getAnimations === 'function') cancelAnimations(el.getAnimations());
    });

    const secTop = sec.getBoundingClientRect().top;
    const nextMap = new Map<string, { el: HTMLElement; y: number }>();
    rowEls.forEach((el) => {
      const key = el.dataset.commitRow;
      if (key) nextMap.set(key, { el, y: el.getBoundingClientRect().top - secTop });
    });

    // 收起动画刚卸载或被中途打断重新展开时，同步清理 .graph-svg 上的 fill:'forwards' clipPath，保证 0 帧隐身/跳变
    for (const prevOid of finishedClosing) {
      const tracked = closingAnimsRef.current.get(prevOid);
      if (tracked) {
        cancelAnimations(tracked.anims);
        closingAnimsRef.current.delete(prevOid);
      }
      const rowEl = nextMap.get(prevOid)?.el;
      const graph = rowEl?.querySelector<SVGSVGElement>('.graph-svg');
      if (graph && typeof graph.getAnimations === 'function') cancelAnimations(graph.getAnimations());
    }

    const expandDur = motionDuration(235, viaKeyboard);
    const collapseDur = motionDuration(220, viaKeyboard);

    const prev = rowFlipPrevRef.current;
    const prevCoords = liveSnap?.rowTops ?? (prev.ready ? prev.map : null);
    if (prevCoords && !reduced) {
      const flipDur =
        newlyOpened.length === 0 && newlyLoaded.length === 0 && newlyClosing.length > 0
          ? collapseDur
          : expandDur;
      for (const [key, { el, y }] of nextMap) {
        const prevY = prevCoords.get(key);
        if (prevY === undefined) continue;
        const dy = prevY - y;
        if (Math.abs(dy) >= 0.5) {
          safeAnimate(
            el,
            [{ transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
            { duration: flipDur, easing: MOTION_EASE },
          );
        }
      }
    }

    // 1. 展开与异步文件到达：全量统一揭幕（取消前 8 条截断），.commit-details 与 .graph-svg 裁剪边与下方行像素咬合
    for (const oid of [...newlyOpened, ...newlyLoaded]) {
      const justOpened = newlyOpened.includes(oid);
      const rowEl = nextMap.get(oid)?.el;
      const details = rowEl?.querySelector<HTMLElement>('.commit-details');
      if (!details) continue;
      const graph = rowEl?.querySelector<SVGSVGElement>('.graph-svg');
      const filesWrap = details.querySelector<HTMLElement>('.commit-files');

      if (typeof details.getAnimations === 'function') cancelAnimations(details.getAnimations());
      if (graph && typeof graph.getAnimations === 'function') cancelAnimations(graph.getAnimations());
      if (filesWrap && typeof filesWrap.getAnimations === 'function')
        cancelAnimations(filesWrap.getAnimations());

      if (reduced) {
        safeAnimate(justOpened ? details : (filesWrap ?? details), [{ opacity: 0 }, { opacity: 1 }], {
          duration: REDUCED_FADE_MS,
          easing: 'ease',
        });
        continue;
      }

      const detailsH = details.offsetHeight;
      const snap = liveSnap?.detailsState.get(oid);

      if (justOpened) {
        const isReopening = Boolean(snap);
        const startClip = isReopening ? Math.max(0, detailsH - snap!.visibleHeight) : detailsH;
        const startOpacity = isReopening ? snap!.opacity : 0;

        if (startClip > 0.5) {
          safeAnimate(
            details,
            [
              { clipPath: `inset(0px 0px ${startClip.toFixed(1)}px 0px)` },
              { clipPath: 'inset(0px 0px 0px 0px)' },
            ],
            { duration: expandDur, easing: MOTION_EASE },
          );
          if (graph) {
            safeAnimate(
              graph,
              [
                { clipPath: `inset(0px 0px ${startClip.toFixed(1)}px 0px)` },
                { clipPath: 'inset(0px 0px 0px 0px)' },
              ],
              { duration: expandDur, easing: MOTION_EASE },
            );
          }
        }
        // Fade timing：新开时在空间拉开约 45% 后整块柔和淡入；中途折返重开时立即从当前透明度衔接
        safeAnimate(details, [{ opacity: startOpacity }, { opacity: 1 }], {
          duration: Math.round(expandDur * (isReopening ? 0.65 : 0.72)),
          delay: isReopening ? 0 : Math.round(expandDur * 0.16),
          easing: 'ease-out',
          fill: isReopening ? 'none' : 'backwards',
        });
      } else {
        const prevVis = snap ? snap.visibleHeight : Math.min(detailsH, 44);
        const startClip = Math.max(0, detailsH - prevVis);
        if (startClip > 0.5) {
          safeAnimate(
            details,
            [
              { clipPath: `inset(0px 0px ${startClip.toFixed(1)}px 0px)` },
              { clipPath: 'inset(0px 0px 0px 0px)' },
            ],
            { duration: expandDur, easing: MOTION_EASE },
          );
          if (graph) {
            safeAnimate(
              graph,
              [
                { clipPath: `inset(0px 0px ${startClip.toFixed(1)}px 0px)` },
                { clipPath: 'inset(0px 0px 0px 0px)' },
              ],
              { duration: expandDur, easing: MOTION_EASE },
            );
          }
        }
        if (filesWrap) {
          safeAnimate(
            filesWrap,
            [
              { opacity: 0, transform: 'translate3d(0, -3px, 0)' },
              { opacity: 1, transform: 'translate3d(0, 0, 0)' },
            ],
            {
              duration: Math.round(expandDur * 0.76),
              delay: Math.round(expandDur * 0.12),
              easing: 'ease-out',
              fill: 'backwards',
            },
          );
        }
      }
    }

    // 2. 对称收回：前 ~32% 快速干净淡出（防重影），clipPath 与 .graph-svg 分支线同步上卷，结束再卸载
    for (const [oid, entry] of newlyClosing) {
      const rowEl = nextMap.get(oid)?.el;
      const details = rowEl?.querySelector<HTMLElement>('.commit-details');
      const graph = rowEl?.querySelector<SVGSVGElement>('.graph-svg');
      const removeClosing = () => {
        setClosing((curr) => {
          if (curr[oid]?.gen !== entry.gen) return curr;
          const next = { ...curr };
          delete next[oid];
          return next;
        });
      };

      if (!details || reduced) {
        removeClosing();
        continue;
      }

      if (typeof details.getAnimations === 'function') cancelAnimations(details.getAnimations());
      if (graph && typeof graph.getAnimations === 'function') cancelAnimations(graph.getAnimations());

      const dur = motionDuration(220, entry.viaKeyboard);
      const anims: Animation[] = [];
      const clipAnim = safeAnimate(
        details,
        [
          { clipPath: `inset(0px 0px ${entry.startClipBottom.toFixed(1)}px 0px)` },
          { clipPath: `inset(0px 0px ${entry.detailsHeight.toFixed(1)}px 0px)` },
        ],
        { duration: dur, easing: MOTION_EASE, fill: 'forwards' },
      );
      if (clipAnim) anims.push(clipAnim);

      const fadeAnim = safeAnimate(details, [{ opacity: entry.startOpacity }, { opacity: 0 }], {
        duration: Math.max(55, Math.round(dur * 0.32)),
        easing: 'ease-out',
        fill: 'forwards',
      });
      if (fadeAnim) anims.push(fadeAnim);

      if (graph) {
        const graphAnim = safeAnimate(
          graph,
          [
            { clipPath: `inset(0px 0px ${entry.startClipBottom.toFixed(1)}px 0px)` },
            { clipPath: `inset(0px 0px ${entry.detailsHeight.toFixed(1)}px 0px)` },
          ],
          { duration: dur, easing: MOTION_EASE, fill: 'forwards' },
        );
        if (graphAnim) anims.push(graphAnim);
      }

      closingAnimsRef.current.set(oid, { gen: entry.gen, anims });
      if (anims.length === 0) {
        removeClosing();
      } else {
        void finishAnimations(anims).then(removeClosing);
      }
    }

    rowFlipPrevRef.current = {
      map: new Map([...nextMap].map(([k, v]) => [k, v.y])),
      ready: true,
    };
    prevExpandedRef.current = new Set(expanded);
    prevClosingRef.current = new Set(Object.keys(closing));
    prevCommitsRef.current = commits;
    const nextLoaded: Record<string, boolean> = {};
    for (const oid of Object.keys(files)) nextLoaded[oid] = true;
    prevLoadedFilesRef.current = nextLoaded;
  }, [collapsed, commits, expanded, closing, files]);

  async function toggle(commit: HistoryCommit) {
    closeHover();
    const viaKeyboard = wasRecentKeyboardInput();
    const reduced = prefersReducedMotion();
    captureLiveSnapshot(viaKeyboard);

    if (expanded.has(commit.oid)) {
      const sec = sectionRef.current;
      let rowEl: HTMLElement | null = null;
      if (sec) {
        sec.querySelectorAll<HTMLElement>('[data-commit-row]').forEach((el) => {
          if (el.dataset.commitRow === commit.oid) rowEl = el;
        });
      }
      const detailsEl = (rowEl as HTMLElement | null)?.querySelector<HTMLElement>('.commit-details');
      const detailsHeight = detailsEl?.offsetHeight ?? 0;
      const snap = liveSnapshotRef.current?.detailsState.get(commit.oid);
      const startClipBottom = snap ? snap.clipBottom : 0;
      const startOpacity = snap ? snap.opacity : 1;

      if (!reduced && detailsEl && detailsHeight - startClipBottom > 1) {
        const headHeight = detailsEl.offsetTop || ROW_H;
        const gen = ++closingGenRef.current;
        setClosing((prev) => ({
          ...prev,
          [commit.oid]: {
            headHeight,
            detailsHeight,
            fullHeight: headHeight + detailsHeight,
            startClipBottom,
            startOpacity,
            viaKeyboard,
            gen,
            filesSnapshot: files[commit.oid],
          },
        }));
      }

      setExpanded((s) => {
        const n = new Set(s);
        n.delete(commit.oid);
        return n;
      });
      closeOwned(repoId, commit.oid);
    } else {
      setClosing((prev) => {
        if (!(commit.oid in prev)) return prev;
        const next = { ...prev };
        delete next[commit.oid];
        return next;
      });
      setExpanded((s) => new Set(s).add(commit.oid));
      if (!files[commit.oid])
        try {
          const result = await call(window.collate.git.commitFiles({ repoId, commitOid: commit.oid }));
          if (expandedRef.current.has(commit.oid)) captureLiveSnapshot(false);
          setFiles((s) => ({ ...s, [commit.oid]: result }));
        } catch (e) {
          useApp.getState().setError(e);
        }
    }
  }

  const toSelection = (commit: HistoryCommit): CommitReviewSelection => ({
    repoId,
    repoName: name,
    commitOid: commit.oid,
    subject: commit.subject,
    author: commit.author,
    time: commit.time,
  });

  const copyText = (text: string, label: string) => {
    const store = useApp.getState();
    void call(window.collate.app.copy({ text }))
      .then(() => store.notify('success', label))
      .catch(store.setError);
  };

  const setSectionNode = (el: HTMLElement | null) => {
    sectionRef.current = el;
    paneRef?.(el);
  };

  const commitRowsContent = (
    <div ref={listRef} className="history-commit-list">
      {commits.map((commit, i) => {
        const parsed = parseRefs(commit.refs);
        const refLabel = parsed.current || parsed.branches[0] || parsed.remotes[0] || parsed.tags[0] || '';
        const isOpen = expanded.has(commit.oid);
        const closingEntry = !isOpen ? closing[commit.oid] : undefined;
        const isClosing = Boolean(closingEntry);
        const commitFiles = isClosing ? closingEntry?.filesSnapshot : files[commit.oid];
        const inReview = selectedCommitOid === commit.oid;
        const isPreviewing = hover?.commit.oid === commit.oid || menu?.commit.oid === commit.oid;
        return (
          <div
            className={`commit-row${inReview ? ' in-review' : ''}${isPreviewing ? ' is-previewing' : ''}${isClosing ? ' is-closing' : ''}`}
            key={commit.oid}
            data-commit-row={commit.oid}
            style={{ paddingLeft: width }}
            onMouseEnter={(e) => showDetail(commit, e.currentTarget)}
            onMouseLeave={scheduleHide}
            onContextMenu={(e) => {
              e.preventDefault();
              closeHover();
              setMenu({ commit, x: e.clientX, y: e.clientY });
            }}
          >
            <Graph row={rows[i]} style={closingEntry ? { height: closingEntry.fullHeight } : undefined} />
            <div className="commit-head-line">
              <button className="commit-title" aria-expanded={isOpen} onClick={() => void toggle(commit)}>
                <span>{commit.subject}</span>
                {refLabel && (
                  <span className={`commit-ref-chip ${parsed.current ? 'current' : ''}`} title={commit.refs}>
                    {refLabel}
                  </span>
                )}
                <ChevronRight size={11} className={`chev-rot ${isOpen ? 'open' : ''}`} />
              </button>
              {onAddReviewCommit && (
                <button
                  className={`icon-btn xs commit-review-act ${inReview ? 'active' : ''}`}
                  title={inReview ? t('history.inReviewScope') : t('history.addToReviewScope')}
                  aria-label={`${inReview ? t('history.inReviewScope') : t('history.addToReviewScope')} ${commit.subject}`}
                  disabled={inReview}
                  onClick={(e) => {
                    e.stopPropagation();
                    closeHover();
                    onAddReviewCommit(toSelection(commit));
                  }}
                >
                  {inReview ? <Check size={11} /> : <ShieldCheck size={12} />}
                </button>
              )}
            </div>
            {(isOpen || isClosing) && (
              <div
                className={`commit-details${isClosing ? ' is-closing' : ''}`}
                inert={isClosing}
                style={closingEntry ? { top: closingEntry.headHeight, left: width } : undefined}
              >
                <div className="commit-meta">
                  <span>{commit.author}</span>
                  <span>·</span>
                  <span>{dateTime(commit.time)}</span>
                  <span>·</span>
                  <span className="mono">{commit.oid.slice(0, 8)}</span>
                </div>
                {!commitFiles ? (
                  <p className="muted">{t('history.loadingFiles')}</p>
                ) : (
                  <div className="commit-files">
                    {commitFiles.map((file) => {
                      const { base, dir } = splitDisplayPath(file.displayPath);
                      const glyph = snapshotFileGlyph(file.change);
                      const selected =
                        preview?.kind === 'commit' &&
                        preview.repoId === repoId &&
                        preview.commitOid === commit.oid &&
                        preview.pathKey === file.pathKey;
                      const tooltip =
                        file.oldDisplayPath && file.oldDisplayPath !== file.displayPath
                          ? `${file.oldDisplayPath} → ${file.displayPath}`
                          : file.displayPath;
                      return (
                        <button
                          className={`history-file${selected ? ' selected' : ''}`}
                          data-preview-trigger
                          key={file.pathKey}
                          title={tooltip}
                          aria-current={selected ? 'true' : undefined}
                          onMouseDown={(event) => {
                            if (shouldSuppressPreviewOnClick(event)) event.preventDefault();
                          }}
                          onClick={(event) => {
                            closeHover();
                            if (shouldSuppressPreviewOnClick(event)) {
                              event.preventDefault();
                              onSuppressPreview?.();
                              return;
                            }
                            open({
                              kind: 'commit',
                              repoId,
                              commitOid: commit.oid,
                              pathKey: file.pathKey,
                              title: `${file.displayPath} · ${commit.oid.slice(0, 8)}`,
                              position: 'drawer',
                              origin: 'left',
                            });
                          }}
                        >
                          <span className={`file-dot ${glyph.kind}`} aria-hidden="true" />
                          <span className={`file-name${glyph.letter === 'D' ? ' is-deleted' : ''}`}>
                            {base}
                          </span>
                          {dir && (
                            <span className="file-dir">
                              <bdi dir="ltr">{dir}</bdi>
                            </span>
                          )}
                          <span className={`file-badge ${glyph.kind}`}>{glyph.letter}</span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </div>
        );
      })}
      {!commits.length && !loading && <div className="side-empty">{t('history.empty')}</div>}
      {loadingMore ? (
        <div className="history-scroll-status" data-commit-row="__load_more__" role="status">
          <span className="spinner sm" aria-hidden="true" />
          <span>{t('history.loadingMore')}</span>
        </div>
      ) : appendError ? (
        <button
          type="button"
          className="load-more is-retry"
          data-commit-row="__load_more__"
          title={appendError.message}
          onClick={() => void load(!appendError.expired)}
        >
          {t('history.retryLoadMore')}
        </button>
      ) : cursor ? (
        autoLoadEnabled ? (
          <div ref={sentinelRef} className="history-scroll-sentinel" data-commit-row="__load_more__">
            <button type="button" className="load-more" disabled={loading} onClick={() => void load(true)}>
              {t('history.loadMore')}
            </button>
          </div>
        ) : (
          <button
            type="button"
            className="load-more"
            data-commit-row="__load_more__"
            disabled={loading}
            onClick={() => void load(true)}
          >
            {paneMode && commits.length >= HISTORY_AUTO_LOAD_LIMIT
              ? t('history.loadMoreWithCount', { count: commits.length })
              : t('history.loadMore')}
          </button>
        )
      ) : (
        !loading &&
        commits.length >= 15 && (
          <div className="history-scroll-status is-end" data-commit-row="__load_more__">
            {t('history.allLoaded', { count: commits.length })}
          </div>
        )
      )}
    </div>
  );

  const scopeSelector = (
    <div className="history-scope-wrap">
      <Segmented className="history-scope-seg" role="group" aria-label={t('history.scopeAria', { name })}>
        <button
          className={scope === 'current' ? 'active' : ''}
          onClick={() => {
            closeHover();
            clearClosingAnims();
            setClosing((prev) => (Object.keys(prev).length ? {} : prev));
            setScope('current');
          }}
        >
          {t('history.currentBranch')}
        </button>
        <button
          className={scope === 'all' ? 'active' : ''}
          onClick={() => {
            closeHover();
            clearClosingAnims();
            setClosing((prev) => (Object.keys(prev).length ? {} : prev));
            setScope('all');
          }}
        >
          {t('history.allBranches')}
        </button>
      </Segmented>
    </div>
  );

  return (
    <section
      ref={setSectionNode}
      className={`history-repository${paneMode ? ` is-pane ${collapsed ? 'is-collapsed' : 'is-expanded'}` : ''}`}
      style={paneMode ? paneStyle : undefined}
    >
      <div className="side-repository-header">
        <button
          aria-expanded={!collapsed}
          aria-label={t('history.repoHistoryAria', { name })}
          onClick={() => {
            closeHover();
            if (!collapsed) {
              clearClosingAnims();
              setClosing((prev) => (Object.keys(prev).length ? {} : prev));
              closeOwned(repoId);
            }
            if (onToggleCollapsed) onToggleCollapsed();
            else setInternalCollapsed(!collapsed);
          }}
        >
          <ChevronRight size={13} className={`chev-rot ${!collapsed ? 'open' : ''}`} />
          {compact && <History size={13} />}
          <strong>{compact ? t('history.titleShort') : name}</strong>
          {!compact && branch && (
            <span className="repo-branch" title={branch}>
              <GitBranch size={10} />
              <span>{branch}</span>
            </span>
          )}
          {!compact &&
            (loading ? (
              <span className="history-repo-count" aria-hidden="true">
                <span className="spinner sm" />
              </span>
            ) : (
              commits.length > 0 && (
                <span className="history-repo-count">{cursor ? `${commits.length}+` : commits.length}</span>
              )
            ))}
        </button>
      </div>
      {!collapsed &&
        (paneMode ? (
          <div ref={bodyRef} className="history-pane-body">
            {scopeSelector}
            <ScrollArea
              layout="fill"
              visibility="subtle"
              topShadow
              viewportRef={scrollRef}
              viewportClassName="history-pane-scroll"
            >
              {commitRowsContent}
            </ScrollArea>
          </div>
        ) : (
          <>
            {scopeSelector}
            {commitRowsContent}
          </>
        ))}
      {hoverPresence.mounted && (hover ?? lastHover) && (
        <CommitDetailPopover
          popRef={popRef}
          open={Boolean(hover)}
          hover={(hover ?? lastHover)!}
          detail={detailCache.current.get((hover ?? lastHover)!.commit.oid)}
          selectedCommitOid={selectedCommitOid}
          onExited={hoverPresence.finishExit}
          onMouseEnter={handlePopMouseEnter}
          onMouseLeave={handlePopMouseLeave}
          onPointerDown={handlePopPointerDown}
          onCopyHash={(oid) => copyText(oid, t('history.copiedHash'))}
          onAddReview={
            onAddReviewCommit
              ? (c) => {
                  closeHover();
                  onAddReviewCommit(toSelection(c));
                }
              : undefined
          }
        />
      )}
      {menuPresence.mounted && (menu ?? lastMenu) && (
        <CommitContextMenu
          open={Boolean(menu)}
          menu={(menu ?? lastMenu)!}
          selectedCommitOid={selectedCommitOid}
          close={() => setMenu(null)}
          onExited={menuPresence.finishExit}
          onAddReview={onAddReviewCommit ? (c) => onAddReviewCommit(toSelection(c)) : undefined}
          onCopyHash={(oid) => copyText(oid, t('history.copiedHash'))}
          onCopySubject={(subject) => copyText(subject, t('history.copiedSubject'))}
        />
      )}
    </section>
  );
}

/**
 * 多仓库提交历史弹性分栏（VS Code SplitView / PaneView 模式）：
 * - 单仓或仅展开 1 仓时自动撑满 100% 侧栏高度；
 * - 2 仓同时展开时 50/50 均分且支持上下拖动分隔条调整比例（双击或按 Enter/Home 恢复均分）；
 * - 3 仓及以上默认展开活跃仓 + 1 仓，其余折为紧凑标题栏贴底停靠；
 * - 每个仓库独立滚动并接近底部自动加载下一页，互不挤压顶飞。
 */
export function HistoryPaneView({
  workspaceId,
  repositories,
  activeRepoId,
  preview = null,
  open,
  closeOwned,
  onSuppressPreview,
  reviewCommits,
  onAddReviewCommit,
  refreshToken = 0,
}: {
  workspaceId: string;
  repositories: Repository[];
  activeRepoId?: string | null;
  preview?: PreviewTarget | null;
  open: Open;
  closeOwned: (repo: string, oid?: string) => void;
  onSuppressPreview?: () => void;
  reviewCommits: CommitReviewSelection[];
  onAddReviewCommit?: (selection: CommitReviewSelection) => void;
  refreshToken?: number;
}) {
  const { t } = useTranslation('workbench');
  const repoIds = useMemo(() => repositories.map((repo) => repo.id), [repositories]);
  const repoKey = repoIds.join('|');

  const [expandedIds, setExpandedIds] = useState<Set<string>>(() =>
    resolveHistoryExpandedRepos(repoIds, null, activeRepoId),
  );
  const [weights, setWeights] = useState<Record<string, number>>({});
  const [draggingSash, setDraggingSash] = useState<number | null>(null);

  const rootRef = useRef<HTMLDivElement>(null);
  const paneRefs = useRef<Map<string, HTMLElement>>(new Map());
  const prevWorkspaceRef = useRef(workspaceId);
  const knownRepoIdsRef = useRef<Set<string>>(new Set(repoIds));
  const paneFlipPrevRef = useRef<{ tops: Map<string, number>; viaKeyboard: boolean } | null>(null);

  useEffect(() => {
    const ids = repoKey ? repoKey.split('|') : [];
    if (prevWorkspaceRef.current !== workspaceId) {
      prevWorkspaceRef.current = workspaceId;
      knownRepoIdsRef.current = new Set(ids);
      paneFlipPrevRef.current = null;
      setWeights({});
      setExpandedIds(resolveHistoryExpandedRepos(ids, null, activeRepoId));
      return;
    }
    setExpandedIds((prev) =>
      resolveHistoryExpandedRepos(ids, prev, activeRepoId, 2, knownRepoIdsRef.current),
    );
    knownRepoIdsRef.current = new Set(ids);
  }, [workspaceId, repoKey, activeRepoId]);

  const snapshotPaneTops = (viaKeyboard = false) => {
    const root = rootRef.current;
    if (!root) return;
    const rootTop = root.getBoundingClientRect().top;
    const tops = new Map<string, number>();
    for (const [id, el] of paneRefs.current) {
      if (el.isConnected) tops.set(id, el.getBoundingClientRect().top - rootTop);
    }
    paneFlipPrevRef.current = { tops, viaKeyboard };
  };

  useLayoutEffect(() => {
    const snap = paneFlipPrevRef.current;
    paneFlipPrevRef.current = null;
    const root = rootRef.current;
    if (!snap || !root || prefersReducedMotion()) return;

    for (const el of paneRefs.current.values()) {
      if (el.isConnected && typeof el.getAnimations === 'function') cancelAnimations(el.getAnimations());
    }
    const rootTop = root.getBoundingClientRect().top;
    const dur = motionDuration(220, snap.viaKeyboard);
    for (const [id, el] of paneRefs.current) {
      if (!el.isConnected) continue;
      const prevTop = snap.tops.get(id);
      if (prevTop === undefined) continue;
      const nextTop = el.getBoundingClientRect().top - rootTop;
      const dy = prevTop - nextTop;
      if (Math.abs(dy) >= 0.5) {
        safeAnimate(
          el,
          [{ transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
          { duration: dur, easing: MOTION_EASE },
        );
      }
    }
  }, [expandedIds, weights]);

  const toggleRepo = (repoId: string) => {
    const viaKeyboard = wasRecentKeyboardInput();
    snapshotPaneTops(viaKeyboard);
    const willOpen = !expandedIds.has(repoId);
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(repoId)) next.delete(repoId);
      else next.add(repoId);
      return next;
    });
    if (willOpen) {
      setWeights((prev) => {
        if (!(repoId in prev)) return prev;
        const next = { ...prev };
        delete next[repoId];
        return next;
      });
    }
  };

  const equalizePanes = (viaKeyboard = false) => {
    snapshotPaneTops(viaKeyboard);
    setWeights({});
  };

  const resizeByDelta = (upperIndex: number, lowerIndex: number, deltaY: number) => {
    const upperRepo = repositories[upperIndex];
    const lowerRepo = repositories[lowerIndex];
    if (!upperRepo || !lowerRepo) return;
    const upperEl = paneRefs.current.get(upperRepo.id);
    const lowerEl = paneRefs.current.get(lowerRepo.id);
    if (!upperEl || !lowerEl) return;
    const baseWeights = repositories.map((repo) => weights[repo.id] ?? 1);
    const nextWeights = resizeAdjacentPaneWeights({
      weights: baseWeights,
      firstIndex: upperIndex,
      secondIndex: lowerIndex,
      firstHeight: upperEl.getBoundingClientRect().height,
      secondHeight: lowerEl.getBoundingClientRect().height,
      deltaY,
    });
    setWeights((prev) => ({
      ...prev,
      [upperRepo.id]: nextWeights[upperIndex],
      [lowerRepo.id]: nextWeights[lowerIndex],
    }));
  };

  const expandedFlags = repositories.map((repo) => expandedIds.has(repo.id));

  return (
    <ScrollArea layout="fill" visibility="subtle" viewportRef={rootRef} viewportClassName="history-paneview">
      {repositories.map((repository, index) => {
        const isExpanded = expandedFlags[index];
        const weight = weights[repository.id] ?? 1;
        const targetIndex = findHistorySashTarget(expandedFlags, index);
        const lowerRepo = targetIndex >= 0 ? repositories[targetIndex] : null;
        return (
          <Fragment key={repository.id}>
            <RepositoryHistory
              repoId={repository.id}
              name={repository.displayName}
              preview={preview}
              open={open}
              closeOwned={closeOwned}
              onSuppressPreview={onSuppressPreview}
              selectedCommitOid={reviewCommits.find((item) => item.repoId === repository.id)?.commitOid}
              onAddReviewCommit={onAddReviewCommit}
              collapsed={!isExpanded}
              onToggleCollapsed={() => toggleRepo(repository.id)}
              paneMode
              paneStyle={isExpanded ? { flex: `${weight} 1 0px` } : undefined}
              paneRef={(el) => {
                if (el) paneRefs.current.set(repository.id, el);
                else paneRefs.current.delete(repository.id);
              }}
              refreshToken={refreshToken}
            />
            {lowerRepo && (
              <div
                className={`history-pane-sash${draggingSash === index ? ' dragging' : ''}`}
                role="separator"
                aria-orientation="horizontal"
                aria-label={t('history.resizePaneAria', {
                  upper: repository.displayName,
                  lower: lowerRepo.displayName,
                })}
                title={t('history.resizePaneTitle')}
                tabIndex={0}
                onDoubleClick={() => equalizePanes(false)}
                onKeyDown={(e) => {
                  if (e.key === 'ArrowUp') {
                    e.preventDefault();
                    resizeByDelta(index, targetIndex, -28);
                  } else if (e.key === 'ArrowDown') {
                    e.preventDefault();
                    resizeByDelta(index, targetIndex, 28);
                  } else if (e.key === 'Home' || e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    equalizePanes(true);
                  }
                }}
                onPointerDown={(e) => {
                  if (e.button !== 0) return;
                  const upperEl = paneRefs.current.get(repository.id);
                  const lowerEl = paneRefs.current.get(lowerRepo.id);
                  if (!upperEl || !lowerEl) return;
                  e.preventDefault();
                  const sash = e.currentTarget;
                  if (typeof sash.setPointerCapture === 'function') {
                    sash.setPointerCapture(e.pointerId);
                  }
                  setDraggingSash(index);
                  const dragLock = beginResizeDrag('row');
                  let finished = false;
                  const startY = e.clientY;
                  const startUpperH = upperEl.getBoundingClientRect().height;
                  const startLowerH = lowerEl.getBoundingClientRect().height;
                  const baseWeights = repositories.map((repo) => weights[repo.id] ?? 1);

                  const onMove = (ev: PointerEvent) => {
                    ev.preventDefault();
                    const nextWeights = resizeAdjacentPaneWeights({
                      weights: baseWeights,
                      firstIndex: index,
                      secondIndex: targetIndex,
                      firstHeight: startUpperH,
                      secondHeight: startLowerH,
                      deltaY: ev.clientY - startY,
                    });
                    setWeights((prev) => ({
                      ...prev,
                      [repository.id]: nextWeights[index],
                      [lowerRepo.id]: nextWeights[targetIndex],
                    }));
                  };
                  const onUp = () => {
                    if (finished) return;
                    finished = true;
                    dragLock.end();
                    setDraggingSash(null);
                    sash.removeEventListener('pointermove', onMove);
                    sash.removeEventListener('pointerup', onUp);
                    sash.removeEventListener('pointercancel', onUp);
                    sash.removeEventListener('lostpointercapture', onUp);
                  };
                  sash.addEventListener('pointermove', onMove);
                  sash.addEventListener('pointerup', onUp);
                  sash.addEventListener('pointercancel', onUp);
                  sash.addEventListener('lostpointercapture', onUp);
                }}
              />
            )}
          </Fragment>
        );
      })}
    </ScrollArea>
  );
}

/** 报告列表三类专属文档图标：同一折叠文档轮廓内嵌 Git 提交节点 / 历史时钟 / 仓库文件夹标志。 */
function ReportTypeIcon({ kind }: { kind: ReportKind }) {
  return (
    <svg
      className={`report-type-icon is-${kind}`}
      width="15"
      height="15"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.35"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3.75 1.75h5.85L13.25 5.4v8.35a1 1 0 0 1-1 1h-8.5a1 1 0 0 1-1-1v-11a1 1 0 0 1 1-1Z" />
      <path d="M9.5 1.75v3.65h3.75" />
      {kind === 'staged' ? (
        <>
          <path d="M4.75 10h1.7M9.55 10h1.7" />
          <circle cx="8" cy="10" r="1.55" />
        </>
      ) : kind === 'commit' ? (
        <>
          <circle cx="8" cy="10" r="2.65" />
          <path d="M8 8.65V10l1.05.65" />
        </>
      ) : kind === 'working-tree' ? (
        <>
          <path d="M5.4 10h5.2" />
          <path d="M8 7.4v5.2" />
        </>
      ) : kind === 'range' ? (
        <>
          <circle cx="5.7" cy="10" r="1.25" />
          <circle cx="10.3" cy="10" r="1.25" />
          <path d="M6.95 10h2.1" />
        </>
      ) : (
        <path d="M5.35 8.2h2.05l.65.8h2.6a.6.6 0 0 1 .6.6v2.15a.6.6 0 0 1-.6.6h-5.3a.6.6 0 0 1-.6-.6V8.8a.6.6 0 0 1 .6-.6Z" />
      )}
    </svg>
  );
}

interface ReportContextMenuState {
  report: ReportSummary;
  x: number;
  y: number;
}

function ReportContextMenu({
  open,
  menu,
  deleteCount,
  close,
  onExited,
  onOpen,
  onExport,
  onDelete,
}: {
  open: boolean;
  menu: ReportContextMenuState;
  deleteCount: number;
  close: () => void;
  onExited: () => void;
  onOpen: (report: ReportSummary) => void;
  onExport: (report: ReportSummary) => void;
  onDelete: (report: ReportSummary) => void;
}) {
  const { t } = useTranslation('workbench');
  const ref = useRef<HTMLDivElement>(null);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);

  useEffect(() => {
    return () => {
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
    };
  }, []);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) close();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') close();
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open, close]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);
    if (open) {
      animsRef.current = animatePopoverEnter(el, { originX: 0, originY: -4, duration: 185 });
    } else {
      const anims = animatePopoverExit(el, { originX: 0, originY: -4, duration: 150 });
      animsRef.current = anims;
      if (anims.length === 0) {
        onExited();
      } else {
        void finishAnimations(anims).then(() => {
          if (genRef.current === myGen) onExited();
        });
      }
    }
  }, [open, menu.x, menu.y, onExited]);

  const pos = positionContextMenu(menu.x, menu.y, 200, 152);

  return createPortal(
    <div
      ref={ref}
      className="context-menu js-motion"
      role="menu"
      inert={!open}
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
          close();
          onOpen(menu.report);
        }}
      >
        <BookOpen size={13} />
        {t('reportList.openReport')}
      </button>
      <button
        role="menuitem"
        onClick={() => {
          close();
          onExport(menu.report);
        }}
      >
        <Download size={13} />
        {t('reportList.exportMarkdown')}
      </button>
      <div className="context-menu-sep" />
      <button
        role="menuitem"
        className="danger"
        onClick={() => {
          close();
          onDelete(menu.report);
        }}
      >
        <Trash2 size={13} />
        {deleteCount > 1
          ? t('reportList.deleteSelectedMenu', { count: deleteCount })
          : t('reportList.deleteReport')}
      </button>
    </div>,
    document.body,
  );
}

export function ReportHistory({
  workspaceId,
  open,
  revision,
  onDelete,
  onDeleteBatch,
  selectedId = null,
  runningReview = null,
  refreshToken = 0,
}: {
  workspaceId: string;
  open: Open;
  revision: string;
  onDelete: (reportId: string) => void;
  onDeleteBatch?: (reportIds: string[]) => void;
  selectedId?: string | null;
  runningReview?: {
    progress?: string;
    active: boolean;
    external?: boolean;
    onOpen: () => void;
  } | null;
  refreshToken?: number;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const [reports, setReports] = useState<ReportSummary[]>([]),
    [cursor, setCursor] = useState<string | null>(null),
    [loadingMore, setLoadingMore] = useState(false),
    [includeHook, setIncludeHook] = useState(false),
    [selection, setSelection] = useState<{ ids: Set<string>; anchor: string | null }>({
      ids: new Set(),
      anchor: null,
    }),
    [deleting, setDeleting] = useState(false),
    [ctxMenu, setCtxMenu] = useState<ReportContextMenuState | null>(null),
    [lastCtxMenu, setLastCtxMenu] = useState<ReportContextMenuState | null>(null);
  const multiSelected = selection.ids;
  const ctxPresence = usePresence(Boolean(ctxMenu), 210);
  const ctrlMouseDownRef = useRef<string | null>(null);
  const loadSeqRef = useRef(0);
  const platform = window.collate.platform;

  if (ctxMenu && ctxMenu !== lastCtxMenu) {
    setLastCtxMenu(ctxMenu);
  }
  const closeCtxMenu = useCallback(() => setCtxMenu(null), []);

  async function load(append = false) {
    if (append && (loadingMore || !cursor)) return;
    const seq = ++loadSeqRef.current;
    if (append) setLoadingMore(true);
    try {
      const page = await call(
        window.collate.reports.list({ workspaceId, cursor: append ? cursor : null, includeHook }),
      );
      if (seq !== loadSeqRef.current) return;
      setReports((prev) => {
        if (!append) return page.items;
        const seen = new Set(prev.map((item) => item.id));
        const fresh = page.items.filter((item) => !seen.has(item.id));
        return fresh.length ? [...prev, ...fresh] : prev;
      });
      setCursor(page.nextCursor);
    } catch (e) {
      if (seq === loadSeqRef.current) useApp.getState().setError(e);
    } finally {
      if (append && seq === loadSeqRef.current) setLoadingMore(false);
    }
  }
  useEffect(() => {
    const seq = ++loadSeqRef.current;
    setLoadingMore(false);
    void call(window.collate.reports.list({ workspaceId, includeHook }))
      .then((p) => {
        if (seq === loadSeqRef.current) {
          setReports(p.items);
          setCursor(p.nextCursor);
        }
      })
      .catch((e) => {
        if (seq === loadSeqRef.current) useApp.getState().setError(e);
      });
    return () => {
      loadSeqRef.current += 1;
    };
  }, [workspaceId, revision, refreshToken, includeHook]);

  useEffect(() => {
    const valid = new Set(reports.map((r) => r.id));
    setSelection((prev) => {
      if (prev.ids.size === 0) return prev;
      const next = new Set([...prev.ids].filter((id) => valid.has(id)));
      return next.size === prev.ids.size ? prev : { ...prev, ids: next };
    });
  }, [reports]);

  useEffect(() => {
    setSelection({ ids: new Set(), anchor: null });
    setCtxMenu(null);
  }, [workspaceId]);

  async function removeMany(ids: string[]) {
    if (!ids.length || deleting) return;
    const prompt =
      ids.length === 1
        ? t('workbench:reportList.deleteSingleConfirm')
        : t('workbench:reportList.deleteBatchConfirm', { count: ids.length });
    if (
      !(await confirmDialog({
        title: t('common:actions.delete'),
        message: prompt,
        confirmLabel: t('common:actions.delete'),
        tone: 'danger',
      }))
    )
      return;
    setDeleting(true);
    try {
      if (ids.length === 1) {
        await call(window.collate.reports.delete({ reportId: ids[0] }));
        onDelete(ids[0]);
      } else {
        await call(window.collate.reports.deleteBatch({ reportIds: ids }));
        if (onDeleteBatch) onDeleteBatch(ids);
        else ids.forEach(onDelete);
      }
      setSelection({ ids: new Set(), anchor: null });
      await load();
    } catch (e) {
      useApp.getState().setError(e);
    } finally {
      setDeleting(false);
    }
  }

  const orderedIds = useMemo(() => reports.map((r) => r.id), [reports]);
  const selectedIds = useMemo(
    () => orderedIds.filter((id) => multiSelected.has(id)),
    [orderedIds, multiSelected],
  );

  return (
    <div
      className="report-history-list"
      tabIndex={-1}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && multiSelected.size > 0) {
          e.stopPropagation();
          setSelection((prev) => ({ ...prev, ids: new Set() }));
        } else if ((e.key === 'Delete' || e.key === 'Backspace') && selectedIds.length > 0) {
          e.preventDefault();
          void removeMany(selectedIds);
        }
      }}
    >
      {selectedIds.length > 0 ? (
        <div
          className="batch-select-bar"
          role="toolbar"
          aria-label={t('workbench:reportList.batchToolbarAria')}
        >
          <span className="batch-select-count">
            {t('workbench:reportList.selectedCount', { count: selectedIds.length })}
          </span>
          <span className="spacer" />
          <button
            type="button"
            className="tool-chip"
            onClick={() =>
              setSelection((prev) => ({
                ...prev,
                ids: selectedIds.length === reports.length ? new Set() : new Set(reports.map((r) => r.id)),
              }))
            }
          >
            {selectedIds.length === reports.length
              ? t('workbench:reportList.deselectAll')
              : t('workbench:reportList.selectAll')}
          </button>
          <button
            type="button"
            className="tool-chip danger-chip"
            disabled={deleting}
            onClick={() => void removeMany(selectedIds)}
          >
            <Trash2 size={11} />
            {t('workbench:reportList.deleteSelected')}
          </button>
          <button
            type="button"
            className="icon-btn xs"
            title={t('workbench:reportList.cancelMultiSelect')}
            aria-label={t('workbench:reportList.cancelMultiSelect')}
            onClick={() => setSelection((prev) => ({ ...prev, ids: new Set() }))}
          >
            <X size={11} />
          </button>
        </div>
      ) : (
        <div className="report-filter-bar">
          {reports.length > 1 ? (
            <span className="multi-select-hint">
              {t('workbench:reportList.multiSelectHint', { mod: platform === 'darwin' ? '⌘' : 'Ctrl' })}
            </span>
          ) : (
            <span className="spacer" />
          )}
          <button
            type="button"
            className={`tool-chip hook-filter-chip${includeHook ? ' active' : ''}`}
            aria-pressed={includeHook}
            onClick={() => setIncludeHook((v) => !v)}
          >
            {includeHook
              ? t('workbench:reportList.hideHookReports')
              : t('workbench:reportList.showHookReports')}
          </button>
        </div>
      )}
      {runningReview && (
        <div className={`report-history-item is-running ${runningReview.active ? 'active' : ''}`}>
          <button
            type="button"
            className="report-history-open"
            onClick={() => {
              setSelection({ ids: new Set(), anchor: null });
              runningReview.onOpen();
            }}
          >
            <span className="report-history-running-title">
              <span className="pill-dot pulse" aria-hidden="true" />
              <span>
                {runningReview.external
                  ? t('workbench:reportList.runningExternalTitle')
                  : t('workbench:reportList.runningTitle')}
              </span>
            </span>
            <small className="report-history-meta report-history-running-progress">
              {runningReview.progress || t('workbench:reportList.runningFallback')}
            </small>
          </button>
        </div>
      )}
      {!reports.length && !runningReview && (
        <div className="side-empty">{t('workbench:reportList.empty')}</div>
      )}
      {reports.map((report) => {
        const isMulti = multiSelected.has(report.id);
        const isCurrent = selectedId === report.id;
        const kind = reportKind(report);
        const usage = reportUsage(report);
        const toolCalls = reportToolCalls(report);
        const title = reportTitle(report, t);
        const targetSummary = reportTargetSummary(report, t);
        const fileStats = reportFileStats(report);
        const durationMs = reportDurationMs(report);
        const filesLabel =
          kind === 'codebase'
            ? t('workbench:report.readFilesRatio', { read: fileStats.read, total: fileStats.total })
            : t('common:counts.files', { count: fileStats.total });
        return (
          <div
            className={`report-history-item ${isCurrent ? 'active' : ''} ${isMulti ? 'multi-selected' : ''}`}
            key={report.id}
            onMouseDown={(e) => {
              if (e.button === 0 && shouldSuppressPreviewOnClick(e)) {
                e.preventDefault();
                if (platform === 'darwin' && e.ctrlKey && !e.metaKey) {
                  ctrlMouseDownRef.current = report.id;
                  const shift = e.shiftKey;
                  setSelection((prev) => {
                    const baseAnchor = prev.anchor ?? selectedId;
                    const result = applyMultiSelect(orderedIds, prev.ids, baseAnchor, report.id, {
                      shift,
                      toggle: true,
                    });
                    return { ids: result.selected, anchor: result.anchor };
                  });
                }
              }
            }}
            onContextMenu={(e) => {
              e.preventDefault();
              if (platform === 'darwin' && ctrlMouseDownRef.current === report.id) {
                ctrlMouseDownRef.current = null;
                return;
              }
              setSelection((prev) =>
                !prev.ids.has(report.id) && prev.ids.size > 0
                  ? { ids: new Set([report.id]), anchor: report.id }
                  : prev,
              );
              setCtxMenu({ report, x: e.clientX, y: e.clientY });
            }}
          >
            <button
              className="report-history-open"
              onClick={(e) => {
                if (ctrlMouseDownRef.current === report.id) {
                  ctrlMouseDownRef.current = null;
                  return;
                }
                const shift = e.shiftKey;
                const toggle = e.metaKey || e.ctrlKey;
                if (shift || toggle) {
                  e.preventDefault();
                  setSelection((prev) => {
                    const baseAnchor = prev.anchor ?? selectedId;
                    const result = applyMultiSelect(orderedIds, prev.ids, baseAnchor, report.id, {
                      shift,
                      toggle,
                    });
                    return { ids: result.selected, anchor: result.anchor };
                  });
                  return;
                }
                setSelection({ ids: new Set(), anchor: report.id });
                open({ kind: 'report', reportId: report.id, title, position: 'drawer' });
              }}
            >
              <span className="report-history-head">
                <ReportTypeIcon kind={kind} />
                <span className="report-history-title">{title}</span>
                {report.trigger && report.trigger !== 'desktop' && (
                  <span className={`report-trigger-tag is-${report.trigger}`}>
                    {report.trigger.toUpperCase()}
                  </span>
                )}
                <time className="report-history-time" title={dateTime(report.createdAt)}>
                  {shortDateTime(report.createdAt)}
                </time>
              </span>
              {targetSummary && (
                <span
                  className={`report-history-target${kind === 'commit' ? ' mono' : ''}`}
                  title={targetSummary}
                >
                  {targetSummary}
                </span>
              )}
              <small className="report-history-meta">
                <span className="tabular">{filesLabel}</span>
                {usage && (
                  <>
                    <span className="meta-sep" aria-hidden="true">
                      ·
                    </span>
                    <span
                      className="mono report-history-tokens"
                      title={formatUsageSummaryTitle(usage, toolCalls, t)}
                    >
                      {formatTokenCompact(usage.totalTokens)} tokens
                    </span>
                  </>
                )}
                {durationMs !== null && (
                  <>
                    <span className="meta-sep" aria-hidden="true">
                      ·
                    </span>
                    <span className="tabular">{formatDuration(durationMs, { subSecond: true })}</span>
                  </>
                )}
              </small>
            </button>
            <div className="report-history-tools">
              <button
                className="icon-btn sm"
                title={t('workbench:reportList.exportMarkdown')}
                onClick={() =>
                  void call(window.collate.reports.export({ reportId: report.id })).catch(
                    useApp.getState().setError,
                  )
                }
              >
                <Download size={13} />
              </button>
              <button
                className="icon-btn sm"
                title={
                  isMulti && selectedIds.length > 1
                    ? t('workbench:reportList.deleteSelectedTitle', { count: selectedIds.length })
                    : t('workbench:reportList.deleteReport')
                }
                disabled={deleting}
                onClick={() => void removeMany(isMulti && selectedIds.length > 1 ? selectedIds : [report.id])}
              >
                <Trash2 size={13} />
              </button>
            </div>
          </div>
        );
      })}
      {cursor && (
        <button className="load-more" disabled={loadingMore} onClick={() => void load(true)}>
          {t('workbench:reportList.loadMore')}
        </button>
      )}
      {ctxPresence.mounted && (ctxMenu ?? lastCtxMenu) && (
        <ReportContextMenu
          open={Boolean(ctxMenu)}
          menu={(ctxMenu ?? lastCtxMenu)!}
          deleteCount={
            multiSelected.has((ctxMenu ?? lastCtxMenu)!.report.id) && selectedIds.length > 1
              ? selectedIds.length
              : 1
          }
          close={closeCtxMenu}
          onExited={ctxPresence.finishExit}
          onOpen={(report) => {
            setSelection({ ids: new Set(), anchor: report.id });
            open({
              kind: 'report',
              reportId: report.id,
              title: reportTitle(report, t),
              position: 'drawer',
            });
          }}
          onExport={(report) => {
            void call(window.collate.reports.export({ reportId: report.id })).catch(
              useApp.getState().setError,
            );
          }}
          onDelete={(report) => {
            const targets =
              multiSelected.has(report.id) && selectedIds.length > 1 ? selectedIds : [report.id];
            void removeMany(targets);
          }}
        />
      )}
    </div>
  );
}
