import type { TFunction } from 'i18next';
import { formatAppError } from '../shared/i18n';
import type {
  AccentTheme,
  AppError,
  ChangeEntry,
  CodebaseReviewSelection,
  CodebaseTargetKind,
  ColorTheme,
  GitOperation,
  ModelSelection,
  PreviewTarget,
  Profile,
  Report,
  ReportReadFile,
  ReportTargetKind,
  ReportTargetMeta,
  Repository,
  RepositoryStatus,
  RepositoryTree,
  SeverityCounts,
  Snapshot,
  Task,
  ThinkingMode,
  Workspace,
} from '../shared/types';
import { isThinkingMode, profileModels } from '../shared/models';
import { BUILTIN_DEPENDENCY_SECURITY_SKILL_ID } from '../shared/rules';

export type { AccentTheme, ColorTheme };

export const ACCENT_THEMES: readonly {
  id: AccentTheme;
  swatches: readonly [string, string];
  lightSwatches: readonly [string, string];
}[] = [
  {
    id: 'copper',
    swatches: ['#f0945a', '#df6f32'],
    lightSwatches: ['#df6f32', '#c2511a'],
  },
  {
    id: 'cyan',
    swatches: ['#67e8f9', '#0ea5e9'],
    lightSwatches: ['#38bdf8', '#0284c7'],
  },
  {
    id: 'cobalt',
    swatches: ['#7aa4f8', '#3b76f6'],
    lightSwatches: ['#60a5fa', '#2563eb'],
  },
  {
    id: 'macaron',
    swatches: ['#f69ec0', '#d96492'],
    lightSwatches: ['#f69ec0', '#d45b88'],
  },
  {
    id: 'pixel-lemon',
    swatches: ['#ffd43b', '#141416'],
    lightSwatches: ['#ffd43b', '#141416'],
  },
];

/** 解析明暗主题偏好：仅显式为 `dark` 时启用深色，其余回退为默认浅色。 */
export function resolveTheme(value: unknown): ColorTheme {
  return value === 'dark' ? 'dark' : 'light';
}

export function resolveAccent(value: unknown): AccentTheme {
  if (value === 'cyan' || value === 'cobalt' || value === 'macaron' || value === 'pixel-lemon') return value;
  return 'copper';
}

let themeSwitchTimer: ReturnType<typeof setTimeout> | undefined;
let themeSwitchRafOuter: number | undefined;
let themeSwitchRafInner: number | undefined;

function cancelPendingThemeSwitch(): void {
  if (themeSwitchTimer !== undefined) {
    clearTimeout(themeSwitchTimer);
    themeSwitchTimer = undefined;
  }
  if (typeof window !== 'undefined' && typeof window.cancelAnimationFrame === 'function') {
    if (themeSwitchRafOuter !== undefined) window.cancelAnimationFrame(themeSwitchRafOuter);
    if (themeSwitchRafInner !== undefined) window.cancelAnimationFrame(themeSwitchRafInner);
  }
  themeSwitchRafOuter = undefined;
  themeSwitchRafInner = undefined;
}

/** 同步根节点上的主题与品牌色属性，保证首帧及切换时 CSS 变量即时生效；切换时临时禁用过渡，避免按钮等控件滞后变色。 */
export function syncDocumentAppearance(theme: ColorTheme, accent: AccentTheme): void {
  if (typeof document === 'undefined') return;
  const root = document.documentElement;
  const hadAppearance = 'theme' in root.dataset || 'accent' in root.dataset;
  const changed = root.dataset.theme !== theme || root.dataset.accent !== accent;
  if (!changed) return;

  if (hadAppearance) {
    cancelPendingThemeSwitch();
    root.dataset.themeSwitching = '';
  }
  root.dataset.theme = theme;
  root.dataset.accent = accent;

  if (hadAppearance) {
    void root.offsetHeight;
    const finish = () => {
      themeSwitchTimer = undefined;
      themeSwitchRafOuter = undefined;
      themeSwitchRafInner = undefined;
      delete root.dataset.themeSwitching;
    };
    if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
      themeSwitchRafOuter = window.requestAnimationFrame(() => {
        themeSwitchRafOuter = undefined;
        themeSwitchRafInner = window.requestAnimationFrame(finish);
      });
    } else {
      themeSwitchTimer = setTimeout(finish, 1);
    }
  }
}

/** 计算右键菜单位置与展开锚点，靠边或靠底时自动反向翻折并贴合鼠标方向展开。 */
export function positionContextMenu(
  x: number,
  y: number,
  width: number,
  height: number,
  viewportWidth = typeof window !== 'undefined' ? window.innerWidth : 1280,
  viewportHeight = typeof window !== 'undefined' ? window.innerHeight : 800,
): { left: number; top: number; origin: string; flippedY: boolean } {
  const flippedX = x + width > viewportWidth - 8 && x - width >= 8;
  const left = flippedX ? x - width : Math.max(8, Math.min(x, viewportWidth - width - 8));
  const flippedY = y + height > viewportHeight - 12 && y - height >= 44;
  const top = flippedY ? y - height : Math.max(44, Math.min(y, viewportHeight - height - 12));
  return {
    left,
    top,
    origin: `${flippedY ? 'bottom' : 'top'} ${flippedX ? 'right' : 'left'}`,
    flippedY,
  };
}

/** macOS 顶部系统菜单栏已常驻应用名且窗口左上角为红绿灯，仅在非 macOS 标题栏展示品牌标志。 */
export function showTitlebarBrand(platform: string): boolean {
  return platform !== 'darwin';
}

export const isStaged = (entry: ChangeEntry) =>
  entry.indexStatus !== '.' && !['?', '!'].includes(entry.indexStatus);

/** 工作区已修改条目（保留部分暂存 MM：同时出现在已暂存与工作区更改两组）。 */
export const isWorktreeChanged = (entry: ChangeEntry) =>
  entry.worktreeStatus !== '.' && !['?', '!'].includes(entry.worktreeStatus);

export const isUntracked = (entry: ChangeEntry) => entry.indexStatus === '?';

export const isPartiallyStaged = (entry: ChangeEntry) => isStaged(entry) && isWorktreeChanged(entry);

export interface ChangeGroupView {
  id: 'index' | 'worktree' | 'untracked';
  label: string;
  files: ChangeEntry[];
  matchedFiles: ChangeEntry[];
}

/**
 * 构建仓库变更分组视图：
 * - 无搜索词时固定保留「暂存的更改」「更改」「未跟踪」三栏，避免点击暂存/取消暂存后整栏消失；
 * - 有搜索词时仅保留命中文件的分组，减少检索干扰。
 */
export function buildChangeGroups(
  entries: ChangeEntry[] | undefined,
  query: string,
  t?: TFunction,
): ChangeGroupView[] {
  if (!entries) return [];
  const staged = entries.filter(isStaged);
  const changed = entries.filter(isWorktreeChanged);
  const untracked = entries.filter(isUntracked);
  const normalizedQuery = query.trim().toLowerCase();
  const match = (files: ChangeEntry[]) =>
    normalizedQuery
      ? files.filter((file) => file.displayPath.toLowerCase().includes(normalizedQuery))
      : files;
  const groups: ChangeGroupView[] = [
    {
      id: 'index',
      label: t ? t('workbench:changes.groupStaged') : '暂存的更改',
      files: staged,
      matchedFiles: match(staged),
    },
    {
      id: 'worktree',
      label: t ? t('workbench:changes.groupWorktree') : '更改',
      files: changed,
      matchedFiles: match(changed),
    },
    {
      id: 'untracked',
      label: t ? t('workbench:changes.groupUntracked') : '未跟踪',
      files: untracked,
      matchedFiles: match(untracked),
    },
  ];
  return normalizedQuery ? groups.filter((group) => group.matchedFiles.length > 0) : groups;
}

export function reportMatchesIndex(report: Report, statuses: RepositoryStatus[]) {
  if (reportKind(report) !== 'staged') return false;
  const staged = statuses.filter((status) => status.entries.some(isStaged));
  return (
    staged.length === report.snapshots.length &&
    report.snapshots.every((snapshot) => {
      const status = staged.find((item) => item.repoId === snapshot.repoId);
      return (
        !!status &&
        !status.indexConflict &&
        status.expected.headOid === snapshot.headOid &&
        status.expected.indexTreeOid === snapshot.indexTreeOid &&
        status.expected.branchRef === snapshot.branchRef
      );
    })
  );
}

const LINE_REF_RE = /(?:#L(\d+)(?:-L?(\d+))?|:(\d+)(?::\d+)?(?:-L?(\d+)(?::\d+)?)?)$/;

function parseReferenceLine(reference: string): { cleanPath: string; line?: number; endLine?: number } {
  const match = reference.match(LINE_REF_RE);
  const rawStart = match ? Number(match[1] ?? match[3]) : NaN;
  const rawEnd = match ? Number(match[2] ?? match[4]) : NaN;
  const hasStart = Number.isInteger(rawStart) && rawStart >= 1;
  const hasEnd = hasStart && Number.isInteger(rawEnd) && rawEnd >= 1;
  const line = hasStart ? (hasEnd ? Math.min(rawStart, rawEnd) : rawStart) : undefined;
  const normalizedEnd = hasEnd ? Math.max(rawStart, rawEnd) : undefined;
  const endLine = line && normalizedEnd && normalizedEnd > line ? normalizedEnd : undefined;
  const cleanPath = reference.replace(/^\.\//, '').replace(LINE_REF_RE, '');
  return { cleanPath, line, endLine };
}

export interface ResolvedLineRange {
  startLine: number;
  endLine: number;
  relocated: boolean;
  originalLine?: number;
}

function normalizeAnchorText(value: string): string {
  return value.replace(/\s+/g, ' ').trim();
}

function isUsableAnchor(norm: string): boolean {
  if (norm.length < 4) return false;
  return /[a-zA-Z0-9_\u4e00-\u9fa5]{3,}/.test(norm);
}

/**
 * 基于报告上下文中的代码片段锚点校正工作区文件行号：
 * 1. 先检查原行号（±1 行容差）是否仍匹配任一锚点，命中则保持原位不漂移；
 * 2. 未命中时先在原行号 ±50 行窗口内按距离由近及远搜索；
 * 3. 若仍未命中且锚点具备足够区分度（归一化长度 >= 8），再回退全文件搜索最近匹配行。
 */
export function resolveAnchoredLineRange(
  text: string,
  line: number,
  endLine?: number,
  anchors?: readonly string[],
): ResolvedLineRange {
  const lines = text.split(/\r?\n/);
  const totalLines = Math.max(1, lines.length);
  const origStart = Math.max(1, Math.min(Math.floor(line), totalLines));
  const origEnd = Math.max(origStart, Math.min(Math.floor(endLine ?? origStart), totalLines));
  const span = origEnd - origStart;

  const usable = [...new Set((anchors ?? []).map(normalizeAnchorText).filter(isUsableAnchor))].sort(
    (a, b) => b.length - a.length,
  );
  if (usable.length === 0) {
    return { startLine: origStart, endLine: origEnd, relocated: false };
  }

  // 快路径：先仅归一化原行号附近（±1 行），命中即直接返回，避免大文件每次点击都做全量归一化。
  const checkStart = Math.max(1, origStart - 1);
  const checkEnd = Math.min(totalLines, origEnd + 1);
  for (let ln = checkStart; ln <= checkEnd; ln++) {
    const candidate = normalizeAnchorText(lines[ln - 1] ?? '');
    if (candidate && usable.some((anchor) => candidate.includes(anchor))) {
      return { startLine: origStart, endLine: origEnd, relocated: false };
    }
  }

  // 惰性缓存按行归一化结果，仅在需要窗口/全文件检索时按需计算。
  const normCache = new Map<number, string>();
  const matchesAt = (lineNo: number, anchor: string): boolean => {
    let candidate = normCache.get(lineNo);
    if (candidate === undefined) {
      candidate = normalizeAnchorText(lines[lineNo - 1] ?? '');
      normCache.set(lineNo, candidate);
    }
    return Boolean(candidate && candidate.includes(anchor));
  };

  // 在原行号 ±50 行窗口内由近及远检索；要求锚点至少 6 字符，降低短通用词误跳风险。
  const nearbyRadius = 50;
  for (const anchor of usable) {
    if (anchor.length < 6) continue;
    for (let delta = 1; delta <= nearbyRadius; delta++) {
      const above = origStart - delta;
      if (above >= 1 && matchesAt(above, anchor)) {
        return {
          startLine: above,
          endLine: Math.min(totalLines, above + span),
          relocated: true,
          originalLine: origStart,
        };
      }
      const below = origStart + delta;
      if (below <= totalLines && matchesAt(below, anchor)) {
        return {
          startLine: below,
          endLine: Math.min(totalLines, below + span),
          relocated: true,
          originalLine: origStart,
        };
      }
    }
  }

  // 全文件回退：仅对较长且具体的代码片段启用，防止短标识符跨文件误跳。
  for (const anchor of usable) {
    if (anchor.length < 8) continue;
    let bestLine = -1;
    let bestDist = Infinity;
    for (let ln = 1; ln <= totalLines; ln++) {
      if (!matchesAt(ln, anchor)) continue;
      const dist = Math.abs(ln - origStart);
      if (dist < bestDist) {
        bestDist = dist;
        bestLine = ln;
      }
    }
    if (bestLine >= 1) {
      return {
        startLine: bestLine,
        endLine: Math.min(totalLines, bestLine + span),
        relocated: bestLine !== origStart,
        ...(bestLine !== origStart ? { originalLine: origStart } : {}),
      };
    }
  }

  return { startLine: origStart, endLine: origEnd, relocated: false };
}

// Report links resolve only against captured files or authorized codebase targets, never arbitrary paths.
export function reportFileTarget(
  report: Report,
  reference: string,
  anchors?: string[],
): PreviewTarget | undefined {
  if (/^[a-z]+:\/\//i.test(reference)) return;
  const { cleanPath, line, endLine } = parseReferenceLine(reference);
  const paths = new Set([cleanPath]);
  try {
    paths.add(decodeURIComponent(cleanPath));
  } catch {
    // A literal '%' can be part of a Git filename; keep exact-path matching.
  }
  if (report.snapshots.length > 0) {
    const matches = report.snapshots.flatMap((snapshot) =>
      snapshot.files
        .filter(
          (file) =>
            paths.has(file.displayPath) || paths.has(`${snapshot.repositoryDisplayName}/${file.displayPath}`),
        )
        .map((file) => ({ snapshot, file })),
    );
    if (matches.length !== 1) return;
    const { snapshot, file } = matches[0];
    return {
      kind: 'snapshot',
      snapshotId: snapshot.id,
      pathKey: file.pathKey,
      ...(line ? { line } : {}),
      ...(endLine ? { endLine } : {}),
      title: file.displayPath,
      position: 'drawer',
      origin: 'right',
    };
  }
  const target = reportTargetMeta(report);
  if (target?.kind !== 'codebase' || target.items.length === 0) return;
  const normalized = [...paths]
    .map((p) => p.replace(/\\/g, '/').replace(/^\/+/, ''))
    .find((p) => p && !p.split('/').some((seg) => seg === '..' || seg === '.'));
  if (!normalized) return;
  const validAnchors = anchors?.length ? anchors : undefined;
  const prefixed = target.items.filter((item) => normalized.startsWith(`${item.repoName}/`));
  if (prefixed.length === 1) {
    const item = prefixed[0];
    const rel = normalized.slice(item.repoName.length + 1);
    if (!rel) return;
    return {
      kind: 'reportFile',
      reportId: report.id,
      repoId: item.repoId,
      path: rel,
      ...(line ? { line } : {}),
      ...(endLine ? { endLine } : {}),
      ...(line && validAnchors ? { anchors: validAnchors } : {}),
      title: target.items.length > 1 ? `${item.repoName}/${rel}` : rel,
      position: 'drawer',
      origin: 'right',
    };
  }
  if (target.items.length === 1) {
    const item = target.items[0];
    return {
      kind: 'reportFile',
      reportId: report.id,
      repoId: item.repoId,
      path: normalized,
      ...(line ? { line } : {}),
      ...(endLine ? { endLine } : {}),
      ...(line && validAnchors ? { anchors: validAnchors } : {}),
      title: normalized,
      position: 'drawer',
      origin: 'right',
    };
  }
  return;
}

/** 解析 git %D refs（兼容 --decorate=full 完整前缀与旧短名），参考 dsh-git-panel / VS Code 分类策略。 */
export function parseRefs(refsStr?: string | null) {
  const out = { current: '', branches: [] as string[], remotes: [] as string[], tags: [] as string[] };
  const push = (kind: 'branches' | 'remotes' | 'tags', name: string) => {
    if (name && !out[kind].includes(name)) out[kind].push(name);
  };
  String(refsStr || '')
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .forEach((raw) => {
      const m = raw.match(/^HEAD -> (.+)$/);
      const name = m ? m[1] : raw;
      if (name === 'HEAD' || name === 'origin/HEAD' || name === 'refs/remotes/origin/HEAD') return;
      if (name.startsWith('tag: ')) {
        push('tags', name.slice(5).replace(/^refs\/tags\//, ''));
        return;
      }
      if (name.startsWith('refs/heads/')) {
        if (m) out.current = name.slice(11);
        else push('branches', name.slice(11));
        return;
      }
      if (name.startsWith('refs/remotes/')) {
        push('remotes', name.slice(13));
        return;
      }
      if (name.startsWith('refs/tags/')) {
        push('tags', name.slice(10));
        return;
      }
      if (m) {
        out.current = name;
        return;
      }
      if (name.includes('/')) push('remotes', name);
      else push('branches', name);
    });
  return out;
}

export function reportTargetMeta(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): ReportTargetMeta | null {
  const raw = report.metadata?.reviewTarget as ReportTargetMeta | undefined;
  if (
    raw &&
    (raw.kind === 'commit' ||
      raw.kind === 'staged' ||
      raw.kind === 'codebase' ||
      raw.kind === 'working-tree' ||
      raw.kind === 'range') &&
    Array.isArray(raw.items)
  )
    return raw;
  if (report.snapshots?.length) {
    const firstKind = report.snapshots[0]?.targetKind;
    const inferredKind: ReportKind = report.snapshots.some((s) => s.targetKind === 'commit')
      ? 'commit'
      : firstKind === 'working-tree'
        ? 'working-tree'
        : firstKind === 'range'
          ? 'range'
          : 'staged';
    return {
      kind: inferredKind,
      items: report.snapshots.map((s) => ({
        repoId: s.repoId,
        repoName: s.repositoryDisplayName,
        commitOid: s.commitOid ?? null,
        commitSubject: s.commitSubject ?? null,
        baseRef: s.baseRef ?? null,
        mergeBaseOid: s.mergeBaseOid ?? null,
        fileCount: s.files.length,
      })),
    };
  }
  return null;
}

export type ReportKind = ReportTargetKind;

export function reportKind(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): ReportKind {
  return reportTargetMeta(report)?.kind ?? 'staged';
}

export function isCommitReport(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): boolean {
  return reportKind(report) === 'commit';
}

export function isCodebaseReport(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): boolean {
  return reportKind(report) === 'codebase';
}

export function isWorkingTreeReport(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): boolean {
  return reportKind(report) === 'working-tree';
}

export function isRangeReport(report: {
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): boolean {
  return reportKind(report) === 'range';
}

/** 读取报告的 4 级严重度计数（历史旧报告无此字段时返回 null，无损降级）。 */
export function reportSeverityCounts(report: { metadata?: Record<string, unknown> }): SeverityCounts | null {
  const raw = report.metadata?.severityCounts;
  if (!raw || typeof raw !== 'object') return null;
  const rec = raw as Record<string, unknown>;
  const critical = typeof rec.critical === 'number' && Number.isFinite(rec.critical) ? rec.critical : null;
  const high = typeof rec.high === 'number' && Number.isFinite(rec.high) ? rec.high : null;
  const medium = typeof rec.medium === 'number' && Number.isFinite(rec.medium) ? rec.medium : null;
  const low = typeof rec.low === 'number' && Number.isFinite(rec.low) ? rec.low : null;
  if (critical === null || high === null || medium === null || low === null) return null;
  return { critical, high, medium, low };
}

/** 将未遗忘的工作空间拆分为用户显式打开的主工作空间与外部 CLI/Hook 隐式工作空间。 */
export function partitionWorkspaces(workspaces: readonly Workspace[]): {
  userWorkspaces: Workspace[];
  cliWorkspaces: Workspace[];
} {
  const userWorkspaces: Workspace[] = [];
  const cliWorkspaces: Workspace[] = [];
  for (const w of workspaces) {
    if (w.forgotten) continue;
    if (w.origin === 'cli') cliWorkspaces.push(w);
    else userWorkspaces.push(w);
  }
  return { userWorkspaces, cliWorkspaces };
}

export function reportReadFiles(report: { metadata?: Record<string, unknown> }): ReportReadFile[] {
  const raw = report.metadata?.readFiles;
  if (!Array.isArray(raw)) return [];
  return raw.filter((item): item is ReportReadFile =>
    Boolean(
      item &&
      typeof item === 'object' &&
      typeof (item as ReportReadFile).repoId === 'string' &&
      typeof (item as ReportReadFile).path === 'string',
    ),
  );
}

/** 统一各类审查报告的规范标题（左侧列表与右侧报告正文共用）。 */
export function reportTitle(
  report: { metadata?: Record<string, unknown>; snapshots?: Snapshot[] },
  t?: TFunction,
): string {
  const kind = reportKind(report);
  if (kind === 'commit') return t ? t('workbench:report.titleCommit') : '历史提交审查报告';
  if (kind === 'working-tree') return t ? t('workbench:report.titleWorkingTree') : '工作区变更审查报告';
  if (kind === 'range') return t ? t('workbench:report.titleRange') : '分支范围审查报告';
  if (kind === 'codebase') {
    const target = reportTargetMeta(report);
    const workspaceOnly = Boolean(
      target?.items.length && target.items.every((item) => item.targetKind === 'workspace'),
    );
    if (workspaceOnly) {
      return t ? t('workbench:report.titleWorkspaceCode') : '代码审查报告';
    }
    return t ? t('workbench:report.titleCodebase') : '仓库代码审查报告';
  }
  return t ? t('workbench:report.titleStaged') : '暂存代码审查报告';
}

/** 提取报告对象的紧凑摘要（仓库名 / 仓库名@hash / 仓库名 (base..HEAD)），供左侧列表第二行与提示复用。 */
export function reportTargetSummary(
  report: { metadata?: Record<string, unknown>; snapshots?: Snapshot[] },
  t?: TFunction,
): string {
  const target = reportTargetMeta(report);
  if (!target || target.items.length === 0) return '';
  const sep = t ? t('workbench:report.listSep') : '、';
  return target.items
    .map((item) => {
      if (target.kind === 'commit') {
        const short = item.commitOid ? item.commitOid.slice(0, 8) : '';
        return short ? `${item.repoName}@${short}` : item.repoName;
      }
      if (target.kind === 'range') {
        return item.baseRef ? `${item.repoName} (${item.baseRef}..HEAD)` : item.repoName;
      }
      if (target.kind === 'codebase' && item.paths?.length) {
        return t
          ? t('workbench:report.dirCount', { repo: item.repoName, count: item.paths.length })
          : `${item.repoName} (${item.paths.length} 目录)`;
      }
      return item.repoName;
    })
    .join(sep);
}

export interface ReportFileStats {
  kind: ReportKind;
  read: number;
  total: number;
}

/** 统一三类审查报告的文件统计（兼容列表摘要无 snapshots、仓库代码审查无 coverage.provided）。 */
export function reportFileStats(report: {
  coverage?: { provided: readonly unknown[] };
  metadata?: Record<string, unknown>;
  snapshots?: Snapshot[];
}): ReportFileStats {
  const kind = reportKind(report);
  const targetMeta = reportTargetMeta(report);
  if (kind === 'codebase') {
    const totalFromTarget = targetMeta?.items.reduce((n, item) => n + item.fileCount, 0) ?? 0;
    const rawScopeTotal = report.metadata?.totalScopeFiles;
    const totalFromMeta =
      typeof rawScopeTotal === 'number' && Number.isFinite(rawScopeTotal) && rawScopeTotal > 0
        ? rawScopeTotal
        : 0;
    const total = totalFromTarget || totalFromMeta;
    const rawFetched = report.metadata?.fetchedFileCount;
    const read =
      typeof rawFetched === 'number' && Number.isFinite(rawFetched) && rawFetched >= 0
        ? rawFetched
        : reportReadFiles(report).length;
    return { kind, read, total };
  }
  const fromSnapshots = report.snapshots?.length
    ? report.snapshots.reduce((n, s) => n + s.files.length, 0)
    : 0;
  const fromTarget = targetMeta?.items.reduce((n, item) => n + item.fileCount, 0) ?? 0;
  const fromCoverage = report.coverage?.provided.length ?? 0;
  const total = fromSnapshots || fromTarget || fromCoverage;
  return { kind, read: total, total };
}

/** 读取报告总耗时（ms）：优先顶层 durationMs，向下兼容仅在 orchestration 记录耗时的历史报告。 */
export function reportDurationMs(report: { metadata?: Record<string, unknown> }): number | null {
  const direct = report.metadata?.durationMs;
  if (typeof direct === 'number' && Number.isFinite(direct) && direct > 0) return direct;
  const orch = report.metadata?.orchestration;
  if (orch && typeof orch === 'object') {
    const nested = (orch as { durationMs?: unknown }).durationMs;
    if (typeof nested === 'number' && Number.isFinite(nested) && nested > 0) return nested;
  }
  return null;
}

/** 读取本次审查使用的 Skill 名称，未选自定义 Skill 时回退为内置默认审查名称。 */
export function reportSkillName(report: { metadata?: Record<string, unknown> }, t?: TFunction): string {
  if (report.metadata?.skillId === BUILTIN_DEPENDENCY_SECURITY_SKILL_ID) {
    return t ? t('workbench:workbench.dependencySecuritySkill') : '依赖安全审查（内置）';
  }
  const raw = report.metadata?.skillName;
  if (typeof raw === 'string' && raw.trim()) return raw.trim();
  return t ? t('workbench:workbench.defaultBuiltinSkill') : '默认审查（内置）';
}

/** 读取本次审查实际生效的思考模式与强度（历史未记录该字段的报告返回 null）。 */
export function reportThinkingMode(report: { metadata?: Record<string, unknown> }): ThinkingMode | null {
  const raw = report.metadata?.thinking;
  return isThinkingMode(raw) ? raw : null;
}

/** 读取本次审查实际派发的子代理数量（无多代理协同则返回 0）。 */
export function reportSubagentCount(report: { metadata?: Record<string, unknown> }): number {
  const orch = report.metadata?.orchestration;
  if (!orch || typeof orch !== 'object') return 0;
  const rec = orch as { mode?: unknown; specialistCount?: unknown };
  if (rec.mode !== 'multi') return 0;
  return typeof rec.specialistCount === 'number' &&
    Number.isFinite(rec.specialistCount) &&
    rec.specialistCount > 0
    ? rec.specialistCount
    : 0;
}

/** 默认内置审查指令正文（复用 shared/rules.ts 单一来源）。 */
export { DEFAULT_REVIEW_TEMPLATE_ZH as DEFAULT_REVIEW_TEMPLATE } from '../shared/rules';

/** 按住 Shift / Ctrl / Cmd 点击文件行时仅用于多选，禁止弹出或保留 Diff 面板。 */
export function shouldSuppressPreviewOnClick(modifiers: {
  shiftKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
}): boolean {
  return Boolean(modifiers.shiftKey || modifiers.ctrlKey || modifiers.metaKey);
}

/** 解析 Shift 范围选择的起点锚点：优先当前锚点，失效时回退到当前高亮预览行（参考 dsh-git-panel）。 */
export function resolveShiftAnchor(
  orderedIds: string[],
  anchor: string | null,
  activeKey: string | null,
): string | null {
  if (anchor && orderedIds.includes(anchor)) return anchor;
  if (activeKey && orderedIds.includes(activeKey)) return activeKey;
  return null;
}

/** 列表多选通用计算（支持 Shift 连续区间与 Ctrl/Cmd 单项反选，参考 VS Code / dsh-git-panel）。 */
export function applyMultiSelect(
  orderedIds: string[],
  current: Set<string>,
  anchor: string | null,
  targetId: string,
  modifiers: { shift: boolean; toggle: boolean },
): { selected: Set<string>; anchor: string } {
  const targetIndex = orderedIds.indexOf(targetId);
  if (targetIndex < 0) return { selected: new Set(current), anchor: anchor ?? targetId };
  if (modifiers.shift) {
    const anchorIndex = anchor ? orderedIds.indexOf(anchor) : -1;
    const range =
      anchorIndex < 0
        ? [targetId]
        : orderedIds.slice(Math.min(anchorIndex, targetIndex), Math.max(anchorIndex, targetIndex) + 1);
    const next = modifiers.toggle ? new Set(current) : new Set<string>();
    for (const item of range) next.add(item);
    return { selected: next, anchor: anchorIndex < 0 ? targetId : anchor! };
  }
  if (modifiers.toggle) {
    const next = new Set(current);
    if (next.has(targetId)) next.delete(targetId);
    else next.add(targetId);
    return { selected: next, anchor: targetId };
  }
  return { selected: new Set([targetId]), anchor: targetId };
}

export function encodeModelChoice(profileId: string, model: string): string {
  return profileId && model ? `${profileId}::${model}` : '';
}

export function decodeModelChoice(value: string): { profileId: string; model: string } | null {
  const idx = value.indexOf('::');
  if (idx <= 0) return null;
  const profileId = value.slice(0, idx);
  const model = value.slice(idx + 2);
  return profileId && model ? { profileId, model } : null;
}

export const MAX_MULTI_REVIEW_MODELS = 12;

/** 清洗多选模型列表：过滤失效服务商或已移除模型并按 (profileId, model) 去重，为空时回退当前单选模型。 */
export function sanitizeSelectedModels(
  raw: unknown,
  profiles: readonly Profile[],
  fallback?: ModelSelection | null,
  maxCount = MAX_MULTI_REVIEW_MODELS,
): ModelSelection[] {
  const allowedByProfile = new Map<string, Set<string>>();
  for (const profile of profiles) {
    allowedByProfile.set(profile.id, new Set(profileModels(profile.config)));
  }
  const out: ModelSelection[] = [];
  const seen = new Set<string>();
  const tryPush = (candidate: unknown) => {
    if (out.length >= maxCount || !candidate || typeof candidate !== 'object') return;
    const rec = candidate as { profileId?: unknown; model?: unknown };
    if (typeof rec.profileId !== 'string' || typeof rec.model !== 'string') return;
    const allowed = allowedByProfile.get(rec.profileId);
    if (!allowed || !allowed.has(rec.model)) return;
    const key = encodeModelChoice(rec.profileId, rec.model);
    if (!key || seen.has(key)) return;
    seen.add(key);
    out.push({ profileId: rec.profileId, model: rec.model });
  };
  if (Array.isArray(raw)) {
    for (const item of raw) tryPush(item);
  }
  if (out.length === 0 && fallback) {
    tryPush(fallback);
  }
  return out;
}

export type ToggleModelSelectionStatus = 'added' | 'removed' | 'min_one' | 'max_reached';

/** 多选模型切换：保证至少保留 1 个模型，并受单次上限约束。 */
export function toggleSelectedModel(
  current: readonly ModelSelection[],
  target: ModelSelection,
  maxCount = MAX_MULTI_REVIEW_MODELS,
): { next: ModelSelection[]; status: ToggleModelSelectionStatus } {
  const targetKey = encodeModelChoice(target.profileId, target.model);
  if (!targetKey) return { next: [...current], status: 'min_one' };
  const exists = current.some((item) => encodeModelChoice(item.profileId, item.model) === targetKey);
  if (exists) {
    if (current.length <= 1) {
      return { next: [...current], status: 'min_one' };
    }
    return {
      next: current.filter((item) => encodeModelChoice(item.profileId, item.model) !== targetKey),
      status: 'removed',
    };
  }
  if (current.length >= maxCount) {
    return { next: [...current], status: 'max_reached' };
  }
  return { next: [...current, target], status: 'added' };
}

/** 标题栏完整路径：按平台还原原生分隔符（Windows 反斜杠 / macOS 斜杠），并去掉 Windows 长路径前缀。 */
export function fullPath(path?: string | null, platform?: string) {
  if (!path) return '';
  if (platform === 'win32') {
    return path
      .replace(/^\\\\\?\\UNC\\/i, '\\\\')
      .replace(/^\\\\\?\\(?=[A-Za-z]:)/, '')
      .replace(/\//g, '\\');
  }
  if (platform === 'darwin') return path.replace(/\\/g, '/');
  return path;
}

/**
 * 仅在当前会话内记录各工作空间最近一次失败的审查任务；
 * 启动时从 SQLite 恢复的历史失败记录不写入此处，避免未发起审查就展示“本次审查失败”。
 */
export function nextSessionFailures(
  current: Record<string, Task>,
  workspaceId: string,
  task: Task,
): Record<string, Task> {
  if (
    (task.state === 'failed' && task.error?.message) ||
    (task.state === 'cancelled' && task.resumable === true)
  ) {
    return { ...current, [workspaceId]: task };
  }
  if (!(workspaceId in current)) return current;
  const next = { ...current };
  delete next[workspaceId];
  return next;
}

/** 当前工作空间无报告时，仅当存在本会话内失败或可继续的已停止审查任务才展示诊断/继续卡片。 */
export function activeSessionFailure(
  sessionFailure: Task | null | undefined,
  hasReport: boolean,
): Task | null {
  if (hasReport || !sessionFailure) return null;
  if (sessionFailure.state === 'failed' && sessionFailure.error?.message) return sessionFailure;
  if (sessionFailure.state === 'cancelled' && sessionFailure.resumable === true) return sessionFailure;
  return null;
}

export interface SelectedReportRef {
  workspaceId: string;
  reportId: string;
}

export type CompletionSwitchDecision =
  | { kind: 'defer_workspace'; workspaceId: string; reportId: string }
  | { kind: 'banner'; reportId: string }
  | { kind: 'auto_switch'; reportId: string; previousReportId: string | null };

/**
 * 决定当前会话发起的审查任务完成后如何切换视图：
 * - 非当前工作空间：暂存到待展示队列，切回该工作空间时再打开；
 * - 当前工作空间且用户正打开 Diff 抽屉对比代码（无论在历史报告还是暂存/准备页）：不强行打断对比，改为横幅 + Toast 提示一键切换；
 * - 其他情况（正在看实时进度页、准备页，或仅浏览历史报告正文未开 Diff 抽屉）：自动切到新报告，
 *   若切走前正在看历史报告则记录 `previousReportId`，便于 Toast 提供「返回刚才查看的报告」入口。
 */
export function resolveCompletionSwitch(params: {
  completed: SelectedReportRef;
  activeWorkspaceId: string;
  currentSelectedReport: SelectedReportRef | null;
  hasActiveDiffPreview: boolean;
}): CompletionSwitchDecision {
  const { completed, activeWorkspaceId, currentSelectedReport, hasActiveDiffPreview } = params;
  if (completed.workspaceId !== activeWorkspaceId) {
    return { kind: 'defer_workspace', workspaceId: completed.workspaceId, reportId: completed.reportId };
  }
  const viewingOtherReport =
    currentSelectedReport &&
    currentSelectedReport.workspaceId === activeWorkspaceId &&
    currentSelectedReport.reportId !== completed.reportId
      ? currentSelectedReport.reportId
      : null;
  const alreadyOnCompleted =
    currentSelectedReport?.workspaceId === activeWorkspaceId &&
    currentSelectedReport.reportId === completed.reportId;
  if (hasActiveDiffPreview && !alreadyOnCompleted) {
    return { kind: 'banner', reportId: completed.reportId };
  }
  return { kind: 'auto_switch', reportId: completed.reportId, previousReportId: viewingOtherReport };
}

/**
 * 格式化审查耗时（遵循 GitHub Actions / Vercel 空格分隔风格，并补齐秒位防等宽抖动）：
 * - < 60s：`0s`、`12s`（当 `subSecond: true` 且 `0 < ms < 1000` 时保留一位小数如 `0.4s`）
 * - 1m ~ 59m 59s：`1m 05s`、`2m 24s`
 * - >= 1h：`1h 02m 05s`
 */
export function formatDuration(ms: number, options?: { subSecond?: boolean }): string {
  const safeMs = Number.isFinite(ms) && ms > 0 ? ms : 0;
  if (options?.subSecond && safeMs > 0 && safeMs < 1000) {
    return `${Math.max(0.1, safeMs / 1000).toFixed(1)}s`;
  }
  const totalSec = Math.floor(safeMs / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const hours = Math.floor(totalSec / 3600);
  const minutes = Math.floor((totalSec % 3600) / 60);
  const seconds = totalSec % 60;
  const ss = String(seconds).padStart(2, '0');
  if (hours > 0) {
    const mm = String(minutes).padStart(2, '0');
    return `${hours}h ${mm}m ${ss}s`;
  }
  return `${minutes}m ${ss}s`;
}

/**
 * 解析当前工作空间应当打开的审查报告 ID：
 * 仅展示当前会话内用户主动点选或本会话刚完成审查的报告，
 * 绝不回退读取 SQLite 中的历史任务报告（避免重启或切换工作空间自动打开旧报告）。
 */
export function resolveActiveReportId(
  selectedReport: SelectedReportRef | null,
  activeWorkspaceId: string,
): string | null {
  if (!activeWorkspaceId || !selectedReport) return null;
  return selectedReport.workspaceId === activeWorkspaceId ? selectedReport.reportId : null;
}

/**
 * 核对本会话主动发起的审查任务集合：
 * 一次消费所有已进入终态（`completed`、`failed` 或 `cancelled`；含零漏洞批处理去重后无独立报告的 `completed`）的任务并移出待观察集合，
 * 防止重复触发并免疫定时 refresh 与事件推送竞态。
 */
export function consumeSettledSessionTasks(
  pendingTaskIds: ReadonlySet<string>,
  tasks: readonly Task[],
): { settled: Task[]; nextPending: Set<string> } {
  if (pendingTaskIds.size === 0 || tasks.length === 0) {
    return { settled: [], nextPending: new Set(pendingTaskIds) };
  }
  const nextPending = new Set(pendingTaskIds);
  const settled: Task[] = [];
  for (const item of tasks) {
    const matchedId = nextPending.has(item.taskId)
      ? item.taskId
      : item.reviewId && nextPending.has(item.reviewId)
        ? item.reviewId
        : null;
    if (!matchedId) continue;
    if (item.state === 'completed' || item.state === 'failed' || item.state === 'cancelled') {
      nextPending.delete(matchedId);
      settled.push(item);
    }
  }
  return { settled, nextPending };
}

/** 单次多模型独立审查批次的前端跟踪状态（单源真相，免疫 SQLite 轮询缺字段与中途删报告）。 */
export interface SessionBatchTracker {
  batchId: string;
  workspaceId: string;
  taskOrder: string[];
  pendingTaskIds: string[];
  /** 每个任务最近一次完整快照（保留 batchId/profileId/model/snapshotIds 与各路独立 error）。 */
  tasksById: Record<string, Task>;
  /** taskId -> reportId（仅保留仍存在、未被删除的报告）。 */
  completedByTask: Record<string, string>;
  /** 已被重试替代的旧失败/已停止任务 ID。 */
  supersededTaskIds: string[];
}

export type SettleSessionBatchResult =
  | {
      kind: 'running';
      nextBatch: SessionBatchTracker;
      completedReportId: string | null;
      invalidateReportIds: string[];
    }
  | {
      kind: 'settled';
      nextBatch: SessionBatchTracker;
      targetReportId: string | null;
      completedCount: number;
      incompleteTasks: Task[];
      hasFailed: boolean;
      retainBatch: boolean;
      invalidateReportIds: string[];
    };

/** 合并同任务快照：当定时 refresh 从 SQLite 读回缺少 batchId/profileId/model 的任务时保留原批次元信息。 */
export function mergeTaskPreservingBatchMeta(
  previous: Task | undefined,
  incoming: Task,
  batchId: string,
): Task {
  const isActiveOrDone = incoming.state === 'completed' || ACTIVE_REVIEW_STATES.includes(incoming.state);
  const resumable = isActiveOrDone
    ? undefined
    : incoming.resumable !== undefined
      ? incoming.resumable
      : incoming.state === 'failed' || incoming.state === 'cancelled'
        ? previous?.resumable
        : undefined;
  return {
    ...previous,
    ...incoming,
    batchId: incoming.batchId ?? previous?.batchId ?? batchId,
    profileId: incoming.profileId ?? previous?.profileId,
    model: incoming.model ?? previous?.model,
    snapshotIds: incoming.snapshotIds?.length ? incoming.snapshotIds : previous?.snapshotIds,
    reportId: incoming.reportId !== undefined ? incoming.reportId : previous?.reportId,
    sharedReportId:
      incoming.sharedReportId !== undefined ? incoming.sharedReportId : previous?.sharedReportId,
    error: incoming.error ?? (incoming.state === 'failed' ? previous?.error : undefined),
    orchestration: incoming.orchestration ?? previous?.orchestration,
    usage: incoming.usage ?? previous?.usage,
    toolCalls: incoming.toolCalls ?? previous?.toolCalls,
    elapsedMs: incoming.elapsedMs ?? previous?.elapsedMs,
    resumable,
  };
}

/** 创建多模型独立审查批次跟踪器。 */
export function createSessionBatchTracker(
  batchId: string,
  workspaceId: string,
  created: readonly Task[],
): SessionBatchTracker {
  const tasksById: Record<string, Task> = {};
  const taskOrder: string[] = [];
  const pendingTaskIds: string[] = [];
  for (const item of created) {
    tasksById[item.taskId] = mergeTaskPreservingBatchMeta(undefined, item, batchId);
    taskOrder.push(item.taskId);
    pendingTaskIds.push(item.taskId);
  }
  return {
    batchId,
    workspaceId,
    taskOrder,
    pendingTaskIds,
    tasksById,
    completedByTask: {},
    supersededTaskIds: [],
  };
}

/** 将最新推送/轮询到的任务状态同步进批次跟踪器，并保留每路模型的完整元信息与错误详情。 */
export function syncBatchTrackerTasks(
  batch: SessionBatchTracker,
  incomingTasks: readonly Task[],
): SessionBatchTracker {
  if (incomingTasks.length === 0) return batch;
  const superseded = new Set(batch.supersededTaskIds);
  let nextTasksById: Record<string, Task> | null = null;
  for (const item of incomingTasks) {
    if (superseded.has(item.taskId)) continue;
    const prev = batch.tasksById[item.taskId];
    if (!prev && item.batchId !== batch.batchId) continue;
    const merged = mergeTaskPreservingBatchMeta(prev, item, batch.batchId);
    if (
      prev &&
      prev.state === merged.state &&
      prev.progress === merged.progress &&
      prev.preview === merged.preview &&
      prev.reportId === merged.reportId &&
      prev.sharedReportId === merged.sharedReportId &&
      prev.error === merged.error &&
      prev.orchestration === merged.orchestration &&
      prev.usage === merged.usage &&
      prev.toolCalls === merged.toolCalls &&
      prev.elapsedMs === merged.elapsedMs &&
      prev.resumable === merged.resumable &&
      prev.snapshotIds === merged.snapshotIds
    ) {
      continue;
    }
    if (!nextTasksById) nextTasksById = { ...batch.tasksById };
    nextTasksById[item.taskId] = merged;
  }
  return nextTasksById ? { ...batch, tasksById: nextTasksById } : batch;
}

/** 返回批次内当前可见的有序任务列表（按初始选择顺序排列，过滤已被重试替代的旧任务）。 */
export function resolveBatchVisibleTasks(batch: SessionBatchTracker, liveTasks?: readonly Task[]): Task[] {
  const synced = liveTasks ? syncBatchTrackerTasks(batch, liveTasks) : batch;
  const superseded = new Set(synced.supersededTaskIds);
  const seen = new Set<string>();
  const ordered: Task[] = [];
  for (const tid of synced.taskOrder) {
    if (superseded.has(tid) || seen.has(tid)) continue;
    const item = synced.tasksById[tid];
    if (item) {
      seen.add(tid);
      ordered.push(item);
    }
  }
  const extras = Object.values(synced.tasksById)
    .filter((item) => !superseded.has(item.taskId) && !seen.has(item.taskId))
    .sort((a, b) => (a.model ?? '').localeCompare(b.model ?? '') || a.taskId.localeCompare(b.taskId));
  return [...ordered, ...extras];
}

/** 返回批次内所有处于失败或已停止状态的任务（用于批次结算后保留单路重试入口）。 */
export function batchIncompleteTasks(batch: SessionBatchTracker, liveTasks?: readonly Task[]): Task[] {
  return resolveBatchVisibleTasks(batch, liveTasks).filter(
    (item) => item.state === 'failed' || item.state === 'cancelled',
  );
}

/** 从批次任务或当前打开报告中提取可复用的冻结快照 ID，用于单模型同快照重试。 */
export function batchReusableSnapshotIds(
  batch: SessionBatchTracker,
  targetTask?: Task | null,
  fallbackReportSnapshots?: readonly { id: string }[] | null,
): string[] | undefined {
  if (targetTask?.snapshotIds && targetTask.snapshotIds.length > 0) {
    return targetTask.snapshotIds;
  }
  for (const item of resolveBatchVisibleTasks(batch)) {
    if (item.snapshotIds && item.snapshotIds.length > 0) {
      return item.snapshotIds;
    }
  }
  if (fallbackReportSnapshots && fallbackReportSnapshots.length > 0) {
    return fallbackReportSnapshots.map((s) => s.id);
  }
  return undefined;
}

/** 登记某一路失败/已停止任务的同任务断点续跑：原位保持 taskId 与卡片顺序并重新进入待观察队列。 */
export function registerBatchResume(batch: SessionBatchTracker, resumed: Task): SessionBatchTracker {
  const tid = resumed.taskId;
  const prev = batch.tasksById[tid];
  const nextOrder = batch.taskOrder.includes(tid) ? batch.taskOrder : [...batch.taskOrder, tid];
  const nextPending = batch.pendingTaskIds.includes(tid)
    ? batch.pendingTaskIds
    : [...batch.pendingTaskIds, tid];
  const nextCompletedByTask = { ...batch.completedByTask };
  delete nextCompletedByTask[tid];
  const nextSuperseded = batch.supersededTaskIds.filter((id) => id !== tid);
  const merged: Task = {
    ...mergeTaskPreservingBatchMeta(prev, resumed, batch.batchId),
    state: resumed.state,
    error: undefined,
    reportId: null,
    resumable: undefined,
  };
  return {
    ...batch,
    taskOrder: nextOrder,
    pendingTaskIds: nextPending,
    tasksById: {
      ...batch.tasksById,
      [tid]: merged,
    },
    completedByTask: nextCompletedByTask,
    supersededTaskIds: nextSuperseded,
  };
}

export type BatchToolbarTab =
  | {
      kind: 'report';
      key: string;
      model: string;
      reportId: string;
      taskId?: string;
      state: 'completed';
    }
  | {
      kind: 'task';
      key: string;
      model: string;
      task: Task;
      state: 'running' | 'failed' | 'cancelled';
    };

/**
 * 统一构造顶部工具栏同批次模型切换标签：
 * - 当前会话有批次跟踪器时，按原顺序合并已完成报告与失败/已停止/续跑中的模型；
 * - 历史会话（无跟踪器）回退使用报告持久化字段 `batchReports`；
 * - 仅在可见模型数 > 1 时展示。
 */
export function resolveBatchToolbarTabs(params: {
  tracker?: SessionBatchTracker | null;
  liveTasks?: readonly Task[];
  reportBatchReports?: readonly { id: string; model: string }[] | null;
}): BatchToolbarTab[] {
  const { tracker, liveTasks, reportBatchReports } = params;
  if (tracker) {
    const visible = resolveBatchVisibleTasks(tracker, liveTasks);
    const items: BatchToolbarTab[] = [];
    const seenReportIds = new Set<string>();
    for (const item of visible) {
      if (item.state === 'completed' && item.reportId) {
        seenReportIds.add(item.reportId);
        items.push({
          kind: 'report',
          key: item.taskId,
          model: item.model || item.taskId,
          reportId: item.reportId,
          taskId: item.taskId,
          state: 'completed',
        });
      } else if (ACTIVE_REVIEW_STATES.includes(item.state)) {
        items.push({
          kind: 'task',
          key: item.taskId,
          model: item.model || item.taskId,
          task: item,
          state: 'running',
        });
      } else if (item.state === 'failed') {
        items.push({
          kind: 'task',
          key: item.taskId,
          model: item.model || item.taskId,
          task: item,
          state: 'failed',
        });
      } else if (item.state === 'cancelled') {
        items.push({
          kind: 'task',
          key: item.taskId,
          model: item.model || item.taskId,
          task: item,
          state: 'cancelled',
        });
      }
    }
    if (reportBatchReports) {
      for (const sibling of reportBatchReports) {
        if (!seenReportIds.has(sibling.id)) {
          seenReportIds.add(sibling.id);
          items.push({
            kind: 'report',
            key: sibling.id,
            model: sibling.model,
            reportId: sibling.id,
            state: 'completed',
          });
        }
      }
    }
    return items.length > 1 ? items : [];
  }
  if (reportBatchReports && reportBatchReports.length > 1) {
    return reportBatchReports.map((sibling) => ({
      kind: 'report' as const,
      key: sibling.id,
      model: sibling.model,
      reportId: sibling.id,
      state: 'completed' as const,
    }));
  }
  return [];
}

/** 登记某一路失败/已停止任务的重试新任务：原位替换卡片顺序、隐藏旧任务并加入待观察列表。 */
export function registerBatchRetry(
  batch: SessionBatchTracker,
  replacedTaskId: string,
  created: Task,
): SessionBatchTracker {
  const nextSuperseded = batch.supersededTaskIds.includes(replacedTaskId)
    ? batch.supersededTaskIds
    : [...batch.supersededTaskIds, replacedTaskId];
  const hasSlot = batch.taskOrder.includes(replacedTaskId);
  const nextOrder = hasSlot
    ? batch.taskOrder.map((id) => (id === replacedTaskId ? created.taskId : id))
    : [...batch.taskOrder, created.taskId];
  const nextPending = [
    ...batch.pendingTaskIds.filter((id) => id !== replacedTaskId && id !== created.taskId),
    created.taskId,
  ];
  const nextCompletedByTask = { ...batch.completedByTask };
  delete nextCompletedByTask[replacedTaskId];
  const nextTasksById = {
    ...batch.tasksById,
    [created.taskId]: mergeTaskPreservingBatchMeta(undefined, created, batch.batchId),
  };
  return {
    ...batch,
    taskOrder: nextOrder,
    pendingTaskIds: nextPending,
    tasksById: nextTasksById,
    completedByTask: nextCompletedByTask,
    supersededTaskIds: nextSuperseded,
  };
}

/** 删除报告时同步裁剪各批次跟踪器中的已删报告引用，避免结算自动打开已不存在的报告。 */
export function pruneDeletedBatchReports(
  batches: Record<string, SessionBatchTracker>,
  deletedReportIds: ReadonlySet<string>,
): Record<string, SessionBatchTracker> {
  if (deletedReportIds.size === 0) return batches;
  let changed = false;
  const next: Record<string, SessionBatchTracker> = {};
  for (const [batchId, batch] of Object.entries(batches)) {
    let batchChanged = false;
    const nextCompleted: Record<string, string> = {};
    for (const [tid, rid] of Object.entries(batch.completedByTask)) {
      if (deletedReportIds.has(rid)) {
        batchChanged = true;
      } else {
        nextCompleted[tid] = rid;
      }
    }
    let nextTasksById: Record<string, Task> | null = null;
    for (const [tid, task] of Object.entries(batch.tasksById)) {
      const dropReport = Boolean(task.reportId && deletedReportIds.has(task.reportId));
      const dropShared = Boolean(task.sharedReportId && deletedReportIds.has(task.sharedReportId));
      if (dropReport || dropShared) {
        if (!nextTasksById) nextTasksById = { ...batch.tasksById };
        nextTasksById[tid] = {
          ...task,
          ...(dropReport ? { reportId: null } : {}),
          ...(dropShared ? { sharedReportId: null } : {}),
        };
        batchChanged = true;
      }
    }
    if (batchChanged) {
      changed = true;
      next[batchId] = {
        ...batch,
        completedByTask: nextCompleted,
        tasksById: nextTasksById ?? batch.tasksById,
      };
    } else {
      next[batchId] = batch;
    }
  }
  return changed ? next : batches;
}

/**
 * 推进多模型批次单路任务落定状态机：
 * - 仍有兄弟运行中：返回 `running`（仅提示单路完成并刷新兄弟报告缓存）；
 * - 最后一路落定：返回 `settled`，仅从仍存活报告中挑选目标报告，并判断是否需要保留批次上下文以供失败/已停止模型重试。
 */
export function settleSessionBatchTask(params: {
  batch: SessionBatchTracker;
  item: Task;
  workspaceTasks: readonly Task[];
  focusedTaskId: string | null;
}): SettleSessionBatchResult {
  const { batch, item, workspaceTasks, focusedTaskId } = params;
  const synced = syncBatchTrackerTasks(batch, workspaceTasks);
  const mergedItem = mergeTaskPreservingBatchMeta(synced.tasksById[item.taskId], item, batch.batchId);
  const nextTasksById = {
    ...synced.tasksById,
    [item.taskId]: mergedItem,
  };
  const nextPending = synced.pendingTaskIds.filter(
    (id) => id !== item.taskId && (!item.reviewId || id !== item.reviewId),
  );
  const nextCompletedByTask = { ...synced.completedByTask };
  if (mergedItem.state === 'completed' && mergedItem.reportId) {
    nextCompletedByTask[item.taskId] = mergedItem.reportId;
  } else if (mergedItem.state === 'failed' || mergedItem.state === 'cancelled') {
    delete nextCompletedByTask[item.taskId];
  }
  const nextBatch: SessionBatchTracker = {
    ...synced,
    pendingTaskIds: nextPending,
    tasksById: nextTasksById,
    completedByTask: nextCompletedByTask,
  };

  const liveReportIds = [...new Set(Object.values(nextCompletedByTask))];
  const visibleTasks = resolveBatchVisibleTasks(nextBatch);
  const hasActiveSibling =
    nextPending.length > 0 ||
    visibleTasks.some((t) => t.taskId !== item.taskId && ACTIVE_REVIEW_STATES.includes(t.state));

  if (hasActiveSibling) {
    return {
      kind: 'running',
      nextBatch,
      completedReportId: mergedItem.state === 'completed' ? (mergedItem.reportId ?? null) : null,
      invalidateReportIds: liveReportIds,
    };
  }

  let targetReportId: string | null =
    (focusedTaskId ? nextCompletedByTask[focusedTaskId] : undefined) ?? null;
  if (!targetReportId) {
    for (const tid of nextBatch.taskOrder) {
      const rid = nextCompletedByTask[tid];
      if (rid) {
        targetReportId = rid;
        break;
      }
    }
  }
  if (!targetReportId) {
    targetReportId = nextCompletedByTask[item.taskId] ?? liveReportIds[0] ?? null;
  }

  const incompleteTasks = batchIncompleteTasks(nextBatch);
  const hasFailed = incompleteTasks.some((t) => t.state === 'failed');
  const hasResumable = incompleteTasks.some((t) => t.resumable === true);
  const retainBatch = incompleteTasks.length > 0 && (liveReportIds.length > 0 || hasFailed || hasResumable);

  return {
    kind: 'settled',
    nextBatch,
    targetReportId,
    completedCount: liveReportIds.length,
    incompleteTasks,
    hasFailed,
    retainBatch,
    invalidateReportIds: liveReportIds,
  };
}

/** 返回指定工作空间当前所有活跃（进行中）的审查任务。 */
export function activeWorkspaceReviewTasks(tasks: readonly Task[]): Task[] {
  return tasks.filter((item) => ACTIVE_REVIEW_STATES.includes(item.state));
}

/** 根据错误码判断是否需要引导用户前往设置补充模型服务或策略配置。 */
export function needsProfileSettings(error?: AppError | null): boolean {
  return Boolean(
    error && ['AUTH_REQUIRED', 'EXECUTOR_NOT_CONFIGURED', 'POLICY_REQUIRED'].includes(error.code),
  );
}

/**
 * 判断一次提交操作是否已实际生成本地 commit：
 * - completed / committed：提交（及可选推送）成功
 * - committed_push_failed / push_outcome_unknown：本地已提交成功，仅推送未完成或待核对
 * 其余状态（如 rejected_before_commit、commit_failed、commit_outcome_unknown、committed_unverified）保留用户输入。
 */
export function isCommittedOperation(operation: Pick<GitOperation, 'state'>): boolean {
  return ['completed', 'committed', 'committed_push_failed', 'push_outcome_unknown'].includes(
    operation.state,
  );
}

/** 提交成功后清空对应仓库的提交消息草稿；若用户在提交过程中已重新输入新内容，则保留新输入。 */
export function clearCommittedDrafts<
  T extends { text: string; edit: number; candidate?: string; previousText?: string },
>(
  drafts: Record<string, T>,
  operations: Pick<GitOperation, 'repoId' | 'state'>[],
  submittedEdits: ReadonlyMap<string, number>,
): Record<string, T> {
  let next: Record<string, T> | null = null;
  for (const op of operations) {
    if (!isCommittedOperation(op)) continue;
    const current = drafts[op.repoId];
    if (!current) continue;
    const expectedEdit = submittedEdits.get(op.repoId);
    if (expectedEdit !== undefined && current.edit !== expectedEdit) continue;
    if (!current.text && current.candidate === undefined && current.previousText === undefined) continue;
    if (!next) next = { ...drafts };
    next[op.repoId] = {
      ...current,
      text: '',
      candidate: undefined,
      ...(current.previousText !== undefined ? { previousText: undefined } : {}),
      edit: current.edit + 1,
    };
  }
  return next ?? drafts;
}

/**
 * 顶部审查工作台工具栏动作按钮显示条件：
 * - 报告阅读态：顶栏右侧仅保留复制与下载按钮，不渲染发起/停止/重新审查按钮；
 * - 实时审查进行中（非报告阅读态）：保留右上角「停止审查」入口；
 * - 准备页 / 历史提交准备页 / 仓库准备页 / 失败页：中间卡片已有主按钮，不在右上角重复渲染。
 */
export function showToolbarReviewButton(params: {
  running: boolean;
  hasReport: boolean;
  commitReadyVisible: boolean;
  repoReadyVisible?: boolean;
}): boolean {
  if (params.hasReport) return false;
  return params.running;
}

export function directoryCoverage(
  selected: string[],
  dir: string,
  platform?: string,
): 'exact' | 'ancestor' | 'none' {
  const norm = normalizeRelPath(dir);
  if (!norm) return 'none';
  const ci = platform === 'win32';
  for (const item of selected) {
    const itemNorm = normalizeRelPath(item);
    if (!itemNorm) continue;
    if (pathEquals(itemNorm, norm, ci)) return 'exact';
    if (pathStrictDescendant(norm, itemNorm, ci)) return 'ancestor';
  }
  return 'none';
}

/** 切换目录过滤前缀：选定父目录时自动收敛掉其已选子目录，保持已选目录互不重叠。 */
export function toggleDirectoryPrefix(current: string[], dir: string, platform?: string): string[] {
  const norm = normalizeRelPath(dir);
  if (!norm) return current;
  const ci = platform === 'win32';
  if (current.some((item) => pathEquals(normalizeRelPath(item), norm, ci))) {
    return current.filter((item) => !pathEquals(normalizeRelPath(item), norm, ci));
  }
  if (current.some((item) => pathStrictDescendant(norm, normalizeRelPath(item), ci))) {
    return current;
  }
  return [...current.filter((item) => !pathStrictDescendant(normalizeRelPath(item), norm, ci)), norm].sort();
}

/** 计算当前仓库选中范围（目录或文件）覆盖的有效文件数（未选具体路径表示整个仓库）。 */
export function countSelectedDirectoryFiles(
  tree: Pick<RepositoryTree, 'totalFiles' | 'directories'> | undefined,
  selectedPaths: string[],
  pathKinds?: Readonly<Record<string, 'file' | 'dir'>>,
  platform?: string,
): number {
  if (!tree) return 0;
  if (selectedPaths.length === 0) return tree.totalFiles;
  const ci = platform === 'win32';
  const byPath = new Map(
    tree.directories.map((d) => [pathFoldKey(normalizeRelPath(d.path), ci), d.fileCount]),
  );
  const kindByKey = new Map<string, 'file' | 'dir'>();
  if (pathKinds) {
    for (const [k, v] of Object.entries(pathKinds)) {
      kindByKey.set(pathFoldKey(normalizeRelPath(k), ci), v);
    }
  }
  const seen = new Set<string>();
  const total = selectedPaths.reduce((sum, prefix) => {
    const key = pathFoldKey(normalizeRelPath(prefix), ci);
    if (!key || !seen.add(key)) return sum;
    const dirCount = byPath.get(key);
    if (dirCount !== undefined) return sum + dirCount;
    if (kindByKey.get(key) === 'file') return sum + 1;
    return sum;
  }, 0);
  return Math.min(tree.totalFiles, total);
}

/** 判断审查范围中的路径项是否为目录（优先采用显式 pathKinds，否则按仓库目录表判定）。 */
export function isDirectoryScopePath(
  tree: Pick<RepositoryTree, 'directories'> | undefined,
  pathKinds: Readonly<Record<string, 'file' | 'dir'>> | undefined,
  path: string,
  platform?: string,
): boolean {
  const ci = platform === 'win32';
  const norm = normalizeRelPath(path);
  if (pathKinds) {
    const direct = pathKinds[path] ?? pathKinds[norm];
    if (direct) return direct === 'dir';
    if (ci) {
      for (const [k, v] of Object.entries(pathKinds)) {
        if (pathEquals(normalizeRelPath(k), norm, true)) return v === 'dir';
      }
    }
  }
  if (tree) return tree.directories.some((d) => pathEquals(normalizeRelPath(d.path), norm, ci));
  return true;
}

/** 与核心 `normalize_dir_prefixes` 对齐的单仓库审查路径数硬上限。 */
export const MAX_SCOPE_PATHS_PER_REPO = 200;

/** 检查代码库审查范围中是否存在单仓库路径数超限的条目；超限时返回首个超限仓库。 */
export function findScopeOverflowRepo(
  scope: readonly CodebaseReviewSelection[],
  maxPaths = MAX_SCOPE_PATHS_PER_REPO,
): CodebaseReviewSelection | null {
  return scope.find((item) => item.paths.length > maxPaths) ?? null;
}

export interface ExplorerScopeTarget {
  repoId: string;
  repoName: string;
  targetKind?: CodebaseTargetKind;
  /** 目标内相对路径；空字符串表示整个仓库或整个工作空间。 */
  path: string;
  kind: 'repo' | 'dir' | 'file';
}

export type ScopeCoverageState = 'exact' | 'ancestor' | 'partial' | 'none';

export type ExplorerGitDecoration = 'conflict' | 'modified' | 'added' | 'untracked';

/** 归一化工作区或仓库内相对路径为正斜杠且无首尾斜杠的形式。 */
export function normalizeRelPath(raw: string): string {
  return raw
    .trim()
    .replace(/\\/g, '/')
    .replace(/^\/+|\/+$/g, '');
}

function normalizeAbsForCompare(raw: string, platform?: string): string {
  const cleaned = fullPath(raw, platform).replace(/\\/g, '/');
  const trimmed =
    cleaned.length > 1 && !/^[A-Za-z]:\/$/.test(cleaned) ? cleaned.replace(/\/+$/, '') : cleaned;
  return platform === 'win32' ? trimmed.toLowerCase() : trimmed;
}

function pathFoldKey(path: string, caseInsensitive: boolean): string {
  return caseInsensitive ? path.toLowerCase() : path;
}

function pathStrictDescendant(target: string, ancestor: string, caseInsensitive: boolean): boolean {
  const a = pathFoldKey(target, caseInsensitive);
  const b = pathFoldKey(ancestor, caseInsensitive);
  return b.length > 0 && a.startsWith(`${b}/`);
}

function pathPrefixMatch(target: string, prefix: string, caseInsensitive: boolean): boolean {
  const a = pathFoldKey(target, caseInsensitive);
  const b = pathFoldKey(prefix, caseInsensitive);
  return a === b || a.startsWith(`${b}/`);
}

function pathEquals(left: string, right: string, caseInsensitive: boolean): boolean {
  return pathFoldKey(left, caseInsensitive) === pathFoldKey(right, caseInsensitive);
}

/** 计算仓库根目录相对工作空间根目录的路径前缀（工作空间即仓库时返回空字符串，不在空间内返回 null）。 */
export function repoPrefixInWorkspace(
  workspaceRoot: string,
  repoRoot: string,
  platform?: string,
): string | null {
  if (!workspaceRoot || !repoRoot) return null;
  const wsCmp = normalizeAbsForCompare(workspaceRoot, platform);
  const repoCmp = normalizeAbsForCompare(repoRoot, platform);
  if (wsCmp === repoCmp) return '';
  const wsPrefix = wsCmp.endsWith('/') ? wsCmp : `${wsCmp}/`;
  if (!repoCmp.startsWith(wsPrefix)) return null;
  const rawRepo = fullPath(repoRoot, platform).replace(/\\/g, '/').replace(/\/+$/, '');
  const rawWs = fullPath(workspaceRoot, platform).replace(/\\/g, '/');
  const rawWsLen = rawWs.endsWith('/') ? rawWs.length : rawWs.length + 1;
  return normalizeRelPath(rawRepo.slice(rawWsLen));
}

/** 若工作区某目录恰好是已发现 Git 仓库的根目录，返回该仓库 descriptor。 */
export function findRepoAtWorkspaceDir(
  workspaceRoot: string,
  repositories: readonly Repository[],
  displayPath: string,
  platform?: string,
): Repository | null {
  const rel = normalizeRelPath(displayPath);
  const ci = platform === 'win32';
  for (const repo of repositories) {
    const prefix = repoPrefixInWorkspace(workspaceRoot, repo.rootDisplayPath, platform);
    if (prefix === null) continue;
    if (rel === '' && prefix === '') return repo;
    if (prefix !== '' && pathEquals(rel, prefix, ci)) return repo;
  }
  return null;
}

/**
 * 将工作区文件浏览器中的任意文件/目录节点解析为可加入代码库审查的目标集合：
 * - 单仓工作区或仓库内部节点：解析到最长前缀匹配仓库（正确处理嵌套仓库/子模块）；
 * - 多仓工作区中的仓库根目录：解析为整个仓库 (`kind: 'repo', path: ''`)；
 * - 包裹多个子仓库的上级容器目录：解析为所包含的全部子仓库；
 * - 位于普通目录（无 Git 仓库、Git 不可用或位于已发现子仓库之外）且提供了 `workspaceId` 时：
 *   解析为工作空间目录目标 (`targetKind: 'workspace'`)，支持无 Git 场景下直接按文件/文件夹审查。
 */
export function resolveWorkspaceNodeTargets(params: {
  workspaceRoot: string;
  workspaceId?: string;
  workspaceName?: string;
  gitAvailable?: boolean;
  repositories: readonly Repository[];
  displayPath: string;
  isDirectory: boolean;
  platform?: string;
}): ExplorerScopeTarget[] {
  const {
    workspaceRoot,
    workspaceId,
    workspaceName,
    gitAvailable = true,
    repositories,
    displayPath,
    isDirectory,
    platform,
  } = params;
  if (!workspaceRoot) return [];
  const rel = normalizeRelPath(displayPath);
  const ci = platform === 'win32';
  const effectiveRepos = gitAvailable ? repositories : [];
  const mapped: Array<{ repo: Repository; prefix: string }> = [];
  for (const repo of effectiveRepos) {
    const prefix = repoPrefixInWorkspace(workspaceRoot, repo.rootDisplayPath, platform);
    if (prefix !== null) mapped.push({ repo, prefix });
  }
  if (mapped.length === 0) {
    if (!workspaceId) return [];
    const name = workspaceName || workspaceId;
    if (!rel) {
      return [{ repoId: workspaceId, repoName: name, targetKind: 'workspace', path: '', kind: 'repo' }];
    }
    return [
      {
        repoId: workspaceId,
        repoName: name,
        targetKind: 'workspace',
        path: rel,
        kind: isDirectory ? 'dir' : 'file',
      },
    ];
  }
  if (!rel) {
    return mapped.map(({ repo }) => ({
      repoId: repo.id,
      repoName: repo.displayName,
      path: '',
      kind: 'repo',
    }));
  }

  let best: { repo: Repository; prefix: string } | null = null;
  for (const item of mapped) {
    const matched = item.prefix === '' || pathPrefixMatch(rel, item.prefix, ci);
    if (matched && (!best || item.prefix.length > best.prefix.length)) {
      best = item;
    }
  }
  if (best) {
    if (best.prefix !== '' && pathEquals(rel, best.prefix, ci)) {
      return [{ repoId: best.repo.id, repoName: best.repo.displayName, path: '', kind: 'repo' }];
    }
    const subPath = best.prefix === '' ? rel : normalizeRelPath(rel.slice(best.prefix.length + 1));
    if (!subPath) {
      return [{ repoId: best.repo.id, repoName: best.repo.displayName, path: '', kind: 'repo' }];
    }
    return [
      {
        repoId: best.repo.id,
        repoName: best.repo.displayName,
        path: subPath,
        kind: isDirectory ? 'dir' : 'file',
      },
    ];
  }

  if (isDirectory) {
    const contained = mapped.filter(({ prefix }) => prefix !== '' && pathPrefixMatch(prefix, rel, ci));
    if (contained.length > 0) {
      return contained.map(({ repo }) => ({
        repoId: repo.id,
        repoName: repo.displayName,
        path: '',
        kind: 'repo',
      }));
    }
  }

  if (workspaceId) {
    return [
      {
        repoId: workspaceId,
        repoName: workspaceName || workspaceId,
        targetKind: 'workspace',
        path: rel,
        kind: isDirectory ? 'dir' : 'file',
      },
    ];
  }

  return [];
}

/** 合并并收敛同一仓库下的文件/目录路径列表：去重并消去已被已选父目录覆盖的子项（win32 大小写折叠比对，保留原始大小写存储）。 */
export function mergeScopePaths(
  currentPaths: readonly string[],
  currentKinds: Readonly<Record<string, 'file' | 'dir'>> | undefined,
  additions: readonly { path: string; kind: 'dir' | 'file' }[],
  platform?: string,
): { paths: string[]; pathKinds: Record<string, 'file' | 'dir'> } {
  const ci = platform === 'win32';
  const entries = new Map<string, { path: string; kind: 'file' | 'dir' }>();
  for (const p of currentPaths) {
    const norm = normalizeRelPath(p);
    if (!norm) continue;
    const key = pathFoldKey(norm, ci);
    const kind = currentKinds?.[p] ?? currentKinds?.[norm] ?? 'dir';
    const prev = entries.get(key);
    entries.set(key, {
      path: prev?.path ?? norm,
      kind: prev?.kind === 'dir' || kind === 'dir' ? 'dir' : 'file',
    });
  }
  for (const item of additions) {
    const norm = normalizeRelPath(item.path);
    if (!norm) continue;
    const key = pathFoldKey(norm, ci);
    const prev = entries.get(key);
    entries.set(key, {
      path: prev?.path ?? norm,
      kind: prev?.kind === 'dir' || item.kind === 'dir' ? 'dir' : 'file',
    });
  }
  // 按折叠键排序，确保父目录始终排在子路径之前（即使 Windows 下父子大小写不同）。
  const sortedKeys = [...entries.keys()].sort();
  const compactKeys: string[] = [];
  for (const candidateKey of sortedKeys) {
    const coveredByParent = compactKeys.some(
      (parentKey) => entries.get(parentKey)?.kind === 'dir' && candidateKey.startsWith(`${parentKey}/`),
    );
    if (!coveredByParent) compactKeys.push(candidateKey);
  }
  const paths: string[] = [];
  const pathKinds: Record<string, 'file' | 'dir'> = {};
  for (const key of compactKeys) {
    const entry = entries.get(key);
    if (!entry) continue;
    paths.push(entry.path);
    pathKinds[entry.path] = entry.kind;
  }
  return { paths, pathKinds };
}

/** 将文件浏览器选中的一组目标合并进代码库审查范围（保持同目标路径互不重叠）。 */
export function addScopeTargets(
  current: readonly CodebaseReviewSelection[],
  targets: readonly ExplorerScopeTarget[],
  platform?: string,
): CodebaseReviewSelection[] {
  if (targets.length === 0) return [...current];
  const byRepo = new Map<
    string,
    {
      repoName: string;
      targetKind?: CodebaseTargetKind;
      whole: boolean;
      items: { path: string; kind: 'dir' | 'file' }[];
    }
  >();
  for (const t of targets) {
    let bucket = byRepo.get(t.repoId);
    if (!bucket) {
      bucket = {
        repoName: t.repoName,
        ...(t.targetKind ? { targetKind: t.targetKind } : {}),
        whole: false,
        items: [],
      };
      byRepo.set(t.repoId, bucket);
    } else if (!bucket.targetKind && t.targetKind) {
      bucket.targetKind = t.targetKind;
    }
    const norm = normalizeRelPath(t.path);
    if (t.kind === 'repo' || !norm) {
      bucket.whole = true;
      bucket.items = [];
    } else if (!bucket.whole) {
      bucket.items.push({ path: norm, kind: t.kind });
    }
  }

  const next = current.map((item) => ({
    ...item,
    paths: [...item.paths],
    ...(item.pathKinds ? { pathKinds: { ...item.pathKinds } } : {}),
  }));

  for (const [repoId, bucket] of byRepo) {
    const idx = next.findIndex((item) => item.repoId === repoId);
    if (idx < 0) {
      if (bucket.whole) {
        next.push({
          repoId,
          repoName: bucket.repoName,
          ...(bucket.targetKind ? { targetKind: bucket.targetKind } : {}),
          paths: [],
          pathKinds: {},
        });
      } else {
        const merged = mergeScopePaths([], undefined, bucket.items, platform);
        next.push({
          repoId,
          repoName: bucket.repoName,
          ...(bucket.targetKind ? { targetKind: bucket.targetKind } : {}),
          paths: merged.paths,
          pathKinds: merged.pathKinds,
        });
      }
      continue;
    }
    const existing = next[idx];
    const resolvedKind = existing.targetKind ?? bucket.targetKind;
    if (bucket.whole || existing.paths.length === 0) {
      next[idx] = {
        repoId,
        repoName: existing.repoName,
        ...(resolvedKind ? { targetKind: resolvedKind } : {}),
        paths: [],
        pathKinds: {},
      };
    } else {
      const merged = mergeScopePaths(existing.paths, existing.pathKinds, bucket.items, platform);
      next[idx] = {
        repoId,
        repoName: existing.repoName,
        ...(resolvedKind ? { targetKind: resolvedKind } : {}),
        paths: merged.paths,
        pathKinds: merged.pathKinds,
      };
    }
  }
  return next;
}

/** 用选中的一组目标替换当前代码库审查范围。 */
export function replaceScopeTargets(
  targets: readonly ExplorerScopeTarget[],
  platform?: string,
): CodebaseReviewSelection[] {
  return addScopeTargets([], targets, platform);
}

/** 从当前代码库审查范围中移出指定目标；若某仓库的显式路径被全部移出则一并移出该仓库，防止误扩大到全仓。 */
export function removeScopeTargets(
  current: readonly CodebaseReviewSelection[],
  targets: readonly ExplorerScopeTarget[],
  platform?: string,
): CodebaseReviewSelection[] {
  if (current.length === 0 || targets.length === 0) return [...current];
  const ci = platform === 'win32';
  const byRepo = new Map<string, { whole: boolean; items: { path: string; kind: 'dir' | 'file' }[] }>();
  for (const t of targets) {
    let bucket = byRepo.get(t.repoId);
    if (!bucket) {
      bucket = { whole: false, items: [] };
      byRepo.set(t.repoId, bucket);
    }
    const norm = normalizeRelPath(t.path);
    if (t.kind === 'repo' || !norm) {
      bucket.whole = true;
    } else {
      bucket.items.push({ path: norm, kind: t.kind });
    }
  }

  const next: CodebaseReviewSelection[] = [];
  for (const existing of current) {
    const bucket = byRepo.get(existing.repoId);
    if (!bucket) {
      next.push(existing);
      continue;
    }
    if (bucket.whole) continue;
    if (existing.paths.length === 0) {
      // 全仓模式下无法仅剔除单个子项，保持原状（UI 对此类节点展示“已被上级包含”状态）。
      next.push(existing);
      continue;
    }
    const remaining = existing.paths.filter((p) => {
      const normP = normalizeRelPath(p);
      return !bucket.items.some(
        (rm) =>
          pathEquals(normP, rm.path, ci) || (rm.kind === 'dir' && pathStrictDescendant(normP, rm.path, ci)),
      );
    });
    if (remaining.length === 0) continue;
    const nextKinds: Record<string, 'file' | 'dir'> = {};
    for (const p of remaining) {
      if (existing.pathKinds?.[p]) nextKinds[p] = existing.pathKinds[p];
    }
    next.push({ ...existing, paths: remaining, pathKinds: nextKinds });
  }
  return next;
}

/** 计算文件浏览器中单个节点相对于当前审查范围的四态覆盖情况（精确选中 / 上级已含 / 子项部分选中 / 未选）。 */
export function scopeCoverageForTargets(
  reviewRepos: readonly CodebaseReviewSelection[],
  targets: readonly ExplorerScopeTarget[],
  platform?: string,
): ScopeCoverageState {
  if (reviewRepos.length === 0 || targets.length === 0) return 'none';
  const ci = platform === 'win32';
  const states: ScopeCoverageState[] = targets.map((t) => {
    const sel = reviewRepos.find((r) => r.repoId === t.repoId);
    if (!sel) return 'none';
    const norm = normalizeRelPath(t.path);
    if (t.kind === 'repo' || !norm) {
      return sel.paths.length === 0 ? 'exact' : 'partial';
    }
    if (sel.paths.length === 0) return 'ancestor';
    const cov = directoryCoverage(sel.paths, norm, platform);
    if (cov === 'exact') return 'exact';
    if (cov === 'ancestor') return 'ancestor';
    if (t.kind === 'dir' && sel.paths.some((p) => pathStrictDescendant(normalizeRelPath(p), norm, ci))) {
      return 'partial';
    }
    return 'none';
  });

  if (states.every((s) => s === 'exact')) return 'exact';
  if (states.every((s) => s === 'exact' || s === 'ancestor')) return 'ancestor';
  if (states.some((s) => s !== 'none')) return 'partial';
  return 'none';
}

const DECORATION_PRIORITY: Record<ExplorerGitDecoration, number> = {
  conflict: 4,
  modified: 3,
  added: 2,
  untracked: 1,
};

function mergeDecoration(
  prev: ExplorerGitDecoration | undefined,
  next: ExplorerGitDecoration,
): ExplorerGitDecoration {
  if (!prev) return next;
  return DECORATION_PRIORITY[next] > DECORATION_PRIORITY[prev] ? next : prev;
}

/** 从各仓库 Git 状态派生工作区文件浏览器的状态着色（文件徽章 + 上级目录变更圆点传播）。 */
export function buildExplorerGitDecorations(
  workspaceRoot: string,
  repositories: readonly Repository[],
  statuses: Readonly<Record<string, RepositoryStatus>>,
  platform?: string,
): {
  files: Map<string, ExplorerGitDecoration>;
  dirs: Map<string, ExplorerGitDecoration>;
} {
  const files = new Map<string, ExplorerGitDecoration>();
  const dirs = new Map<string, ExplorerGitDecoration>();
  if (!workspaceRoot || repositories.length === 0) return { files, dirs };

  const ci = platform === 'win32';
  for (const repo of repositories) {
    const status = statuses[repo.id];
    if (!status?.entries.length) continue;
    const prefix = repoPrefixInWorkspace(workspaceRoot, repo.rootDisplayPath, platform);
    if (prefix === null) continue;
    for (const entry of status.entries) {
      const rel = normalizeRelPath(entry.displayPath);
      if (!rel) continue;
      let deco: ExplorerGitDecoration | null = null;
      if (entry.conflict) deco = 'conflict';
      else if (isUntracked(entry)) deco = 'untracked';
      else if (entry.indexStatus === 'A') deco = 'added';
      else if (isStaged(entry) || isWorktreeChanged(entry)) deco = 'modified';
      if (!deco) continue;

      const wsRel = pathFoldKey(prefix ? `${prefix}/${rel}` : rel, ci);
      files.set(wsRel, mergeDecoration(files.get(wsRel), deco));
      let idx = wsRel.lastIndexOf('/');
      while (idx > 0) {
        const parent = wsRel.slice(0, idx);
        dirs.set(parent, mergeDecoration(dirs.get(parent), deco));
        idx = parent.lastIndexOf('/');
      }
    }
  }
  return { files, dirs };
}

export interface ResetTarget {
  planId: string;
  repoId: string;
  repoName: string;
  branchName: string;
  branchRef: string | null;
  headOid: string;
  targetOid: string;
  mode: 'soft' | 'hard';
  /** Hard Reset 会一并丢弃的已跟踪改动；Soft Reset 为空。 */
  discardPaths: string[];
  /** 与目标提交路径冲突的本地未跟踪/被忽略文件或目录；非空时默认中止 Hard Reset。 */
  untrackedConflicts: string[];
}

/** 从状态列表中筛选已跟踪改动路径（供单测与辅助展示；实际重置前以 Core `git.prepareReset` 计划为准）。 */
export function resetDiscardPaths(entries: RepositoryStatus['entries']): string[] {
  return entries.filter((entry) => entry.indexStatus !== '?').map((entry) => entry.displayPath);
}

export interface PushFailContext {
  repoId: string;
  repoName: string;
  branchName: string;
  branchRef: string | null;
  operation: GitOperation;
  commitOid: string | null;
  redoMessage: string | null;
  fromCommit: boolean;
  noUpstream: boolean;
  upstreamCommand: string | null;
  aheadCount: number | null;
}

/** 判断提交并推送的结果是否属于「本地已提交、推送失败或状态未知」，需弹窗提醒重试或 Reset。 */
export function isPushFailedOperation(operation: Pick<GitOperation, 'state' | 'error'>): boolean {
  return Boolean(
    operation.error && ['committed_push_failed', 'push_outcome_unknown'].includes(operation.state),
  );
}

/** 构造推送失败弹窗上下文（参考 dsh-git-panel PushFailModal）。 */
export function buildPushFailContext(params: {
  repoId: string;
  repoName: string;
  branchName?: string | null;
  branchRef?: string | null;
  operation: GitOperation;
  headOid?: string | null;
  redoMessage?: string | null;
  fromCommit: boolean;
  aheadCount?: number | null;
}): PushFailContext {
  const branchName = params.branchName || 'detached HEAD';
  const branchRef =
    params.branchRef !== undefined
      ? params.branchRef
      : branchName && branchName !== 'detached HEAD'
        ? `refs/heads/${branchName}`
        : null;
  const noUpstream = params.operation.error?.code === 'UPSTREAM_REQUIRED';
  const upstreamCommand =
    noUpstream && branchName && branchName !== 'detached HEAD' ? `git push -u origin ${branchName}` : null;
  return {
    repoId: params.repoId,
    repoName: params.repoName,
    branchName,
    branchRef,
    operation: params.operation,
    commitOid: params.fromCommit ? (params.operation.actualCommitOid ?? params.headOid ?? null) : null,
    redoMessage: params.redoMessage?.trim() ? params.redoMessage : null,
    fromCommit: params.fromCommit,
    noUpstream,
    upstreamCommand,
    aheadCount: params.aheadCount ?? null,
  };
}

/** 推送失败弹窗等宽诊断区正文：优先展示 Git 报错原文，无上游时附带可执行建议命令。 */
export function pushFailDetailText(ctx: PushFailContext, t?: TFunction): string {
  const message = ctx.operation.error
    ? t
      ? formatAppError(ctx.operation.error, t).trim()
      : (ctx.operation.error.message?.trim() ?? '')
    : '';
  if (ctx.noUpstream && ctx.upstreamCommand) {
    return message ? `${message}\n\n${ctx.upstreamCommand}` : ctx.upstreamCommand;
  }
  if (message) return message;
  if (ctx.upstreamCommand) return ctx.upstreamCommand;
  return t ? t('workbench:gitModals.defaultPushFailDetail') : '推送失败，请检查远端状态与网络连接。';
}

export interface ContainsLike {
  contains(node: never): boolean;
}

/**
 * 判断 capture 阶段的 scroll 事件是否应关闭锚定在侧栏列表上的浮层。
 * - 浮层自身及其内部滚动（滚轮、滚动条点击/拖动、选区或聚焦滚动）不关闭；
 * - 仅当滚动目标是文档根或列表祖先滚动容器（如 .panel-scroll）时关闭，避免浮层错位。
 */
export function shouldCloseAnchoredPopoverOnScroll(params: {
  target: unknown;
  anchorContainer: ContainsLike | null;
  popoverElement: ContainsLike | null;
  rootTargets?: readonly unknown[];
}): boolean {
  const { target, anchorContainer, popoverElement, rootTargets = [] } = params;
  if (!target) return false;
  if (rootTargets.includes(target)) return true;
  if (target === popoverElement) return false;
  if (
    typeof target !== 'object' ||
    !('contains' in target) ||
    typeof (target as ContainsLike).contains !== 'function'
  ) {
    return false;
  }
  if (popoverElement && popoverElement.contains(target as never)) {
    return false;
  }
  return Boolean(anchorContainer && (target as ContainsLike).contains(anchorContainer as never));
}

/** 计算提交详情浮层的纵向位置：按真实高度贴紧视口边界，避免短内容因预估过高而脱离底部提交行。 */
export function clampCommitPopoverTop(
  anchorTop: number,
  popHeight: number,
  viewportHeight: number,
  minTop = 48,
  bottomMargin = 34,
): number {
  const safeHeight = Math.max(0, popHeight);
  const maxTop = Math.max(minTop, viewportHeight - safeHeight - bottomMargin);
  return Math.max(minTop, Math.min(anchorTop - 8, maxTop));
}

export interface ScopeChipLabel {
  name: string;
  hint?: string;
}

/**
 * 为准备页文件胶囊生成紧凑标签：
 * - 默认仅展示文件名（完整路径保留在 title 悬停提示）；
 * - 若同批列表中存在同名文件，则按最小区分目录（或跨仓同名时的仓库名）生成弱化副标，避免撞名混淆。
 */
export function formatScopeChipLabels(
  items: readonly { path: string; repoName?: string }[],
): ScopeChipLabel[] {
  const split = items.map((item) => {
    const norm = item.path.replace(/\\/g, '/').replace(/^\/+/, '');
    const parts = norm.split('/').filter(Boolean);
    const name = parts.pop() ?? item.path;
    return { name, dirs: parts, repoName: item.repoName };
  });

  const groups = new Map<string, number[]>();
  split.forEach((entry, idx) => {
    const list = groups.get(entry.name) ?? [];
    list.push(idx);
    groups.set(entry.name, list);
  });

  const result: ScopeChipLabel[] = split.map((entry) => ({ name: entry.name }));

  for (const indices of groups.values()) {
    if (indices.length <= 1) continue;
    let depth = 1;
    const maxDepth = Math.max(...indices.map((i) => split[i].dirs.length));
    while (depth <= maxDepth) {
      const candidates = indices.map((i) => {
        const dirs = split[i].dirs;
        if (dirs.length === 0) return '';
        const slice = dirs.slice(-depth).join('/');
        return dirs.length > depth ? `…/${slice}` : slice;
      });
      if (new Set(candidates).size === indices.length) {
        indices.forEach((idx, pos) => {
          const hint = candidates[pos] || split[idx].repoName;
          result[idx] = { name: split[idx].name, ...(hint ? { hint } : {}) };
        });
        break;
      }
      depth += 1;
    }
    if (depth > maxDepth) {
      indices.forEach((idx) => {
        const { dirs, repoName } = split[idx];
        const dirTail = dirs.length > 0 ? dirs[dirs.length - 1] : '';
        const hint = repoName
          ? dirTail
            ? `${repoName}/${dirs.length > 1 ? '…/' : ''}${dirTail}`
            : repoName
          : dirs.join('/');
        result[idx] = { name: split[idx].name, ...(hint ? { hint } : {}) };
      });
    }
  }
  return result;
}

/** 仍在占用审查流水线的任务状态（供 UI 展示与轮询门控共用）。 */
export const ACTIVE_REVIEW_STATES: readonly string[] = [
  'capturing',
  'queued',
  'preparing',
  'running',
  'finalizing',
  'cancel_requested',
];

export const POLL_BASE_MS = 4_000;
export const POLL_MAX_MS = 30_000;
export const POLL_REVIEW_MS = 30_000;

export function hasActiveReviewTask(
  tasksByWorkspace: Record<string, readonly Task[]>,
  activeWorkspaceId?: string,
): boolean {
  if (activeWorkspaceId) {
    return (tasksByWorkspace[activeWorkspaceId] ?? []).some((item) =>
      ACTIVE_REVIEW_STATES.includes(item.state),
    );
  }
  return Object.values(tasksByWorkspace).some((list) =>
    list.some((item) => ACTIVE_REVIEW_STATES.includes(item.state)),
  );
}

/** 生成当前工作空间各仓库的轻量状态签名，用于判断轮询期间是否发生变化以决定是否退避。 */
export function workspaceStatusSignature(
  repoIds: readonly string[],
  statuses: Record<string, RepositoryStatus | undefined>,
): string {
  return [...repoIds]
    .sort()
    .map((id) => {
      const s = statuses[id];
      if (!s) return `${id}:none`;
      const up = s.upstream
        ? `${s.upstream.remote}/${s.upstream.targetRef}+${s.upstream.ahead}-${s.upstream.behind}`
        : '-';
      return `${id}:${s.expected.fingerprint}:${s.indexConflict ? 1 : 0}:${up}`;
    })
    .join('|');
}

/**
 * 计算下一次后台轮询间隔：
 * - 审查运行期间降频到 30s，避免每 4s 抢占 core 串行请求队列；
 * - 检测到状态变化时立即重置回 4s；
 * - 连续无变化时按 4s → 8s → 16s → 30s 指数退避。
 */
export function nextPollDelayMs(params: {
  currentMs: number;
  changed: boolean;
  reviewActive: boolean;
}): number {
  if (params.reviewActive) return POLL_REVIEW_MS;
  if (params.changed) return POLL_BASE_MS;
  const base = params.currentMs >= POLL_BASE_MS ? params.currentMs : POLL_BASE_MS;
  return Math.min(POLL_MAX_MS, base * 2);
}

/** 拆分展示路径为文件名与父目录（兼容正/反斜杠，根目录文件返回空目录）。 */
export function splitDisplayPath(path: string): { base: string; dir: string } {
  const normalized = path.replace(/\\/g, '/');
  const index = normalized.lastIndexOf('/');
  return index < 0
    ? { base: normalized, dir: '' }
    : { base: normalized.slice(index + 1), dir: normalized.slice(0, index) };
}

export type FileGlyphKind = 'added' | 'modified' | 'deleted' | 'renamed';

/** 将提交/快照文件变更类型映射为与提交页一致的字母徽标与状态色语义。 */
export function snapshotFileGlyph(change: string): { letter: string; kind: FileGlyphKind } {
  switch (change) {
    case 'added':
      return { letter: 'A', kind: 'added' };
    case 'deleted':
      return { letter: 'D', kind: 'deleted' };
    case 'renamed':
      return { letter: 'R', kind: 'renamed' };
    case 'copied':
      return { letter: 'C', kind: 'added' };
    case 'typechanged':
      return { letter: 'T', kind: 'modified' };
    case 'modified':
      return { letter: 'M', kind: 'modified' };
    default:
      return { letter: (change[0] ?? 'M').toUpperCase(), kind: 'modified' };
  }
}

export const HISTORY_AUTO_LOAD_LIMIT = 400;
export const HISTORY_PANE_MIN_HEIGHT = 160;

/**
 * 计算多仓库历史弹性分栏（VS Code PaneView 风格）的展开仓库集合：
 * - 初次进入工作空间：1~2 个仓库默认全部展开；3 个及以上仓库默认展开当前活跃仓库加 1 个相邻仓库（最多 2 个），其余折叠贴底停靠；
 * - 仓库列表增量变化：保留用户既有展开/折叠偏好，仅在已展开数量不足上限时自动展开新发现仓库。
 */
export function resolveHistoryExpandedRepos(
  repoIds: readonly string[],
  currentExpanded: ReadonlySet<string> | null,
  activeRepoId?: string | null,
  maxDefaultOpen = 2,
  knownRepoIds?: ReadonlySet<string>,
): Set<string> {
  const valid = new Set(repoIds);
  if (repoIds.length === 0) return new Set();

  if (currentExpanded === null) {
    const next = new Set<string>();
    if (repoIds.length <= maxDefaultOpen) {
      for (const id of repoIds) next.add(id);
      return next;
    }
    if (activeRepoId && valid.has(activeRepoId)) {
      next.add(activeRepoId);
    }
    for (const id of repoIds) {
      if (next.size >= maxDefaultOpen) break;
      next.add(id);
    }
    return next;
  }

  const next = new Set<string>();
  for (const id of currentExpanded) {
    if (valid.has(id)) next.add(id);
  }
  if (knownRepoIds) {
    if (
      next.size < maxDefaultOpen &&
      activeRepoId &&
      valid.has(activeRepoId) &&
      !knownRepoIds.has(activeRepoId)
    ) {
      next.add(activeRepoId);
    }
    for (const id of repoIds) {
      if (next.size >= maxDefaultOpen) break;
      if (!knownRepoIds.has(id)) next.add(id);
    }
  }
  return next;
}

/**
 * 查找位于 `index` 下方第一个同为展开态的仓库索引，作为水平拖拽分隔条的配对下栏。
 * 若 `index` 自身未展开或下方已无展开栏，返回 -1（无需渲染分隔条）。
 */
export function findHistorySashTarget(expandedFlags: readonly boolean[], index: number): number {
  if (index < 0 || index >= expandedFlags.length || !expandedFlags[index]) return -1;
  for (let i = index + 1; i < expandedFlags.length; i++) {
    if (expandedFlags[i]) return i;
  }
  return -1;
}

/** 根据拖拽垂直偏移重新分配相邻两个展开历史分栏的弹性权重，并按最小高度安全钳制。 */
export function resizeAdjacentPaneWeights(params: {
  weights: readonly number[];
  firstIndex: number;
  secondIndex: number;
  firstHeight: number;
  secondHeight: number;
  deltaY: number;
  minHeight?: number;
}): number[] {
  const {
    weights,
    firstIndex,
    secondIndex,
    firstHeight,
    secondHeight,
    deltaY,
    minHeight = HISTORY_PANE_MIN_HEIGHT,
  } = params;
  const totalHeight = firstHeight + secondHeight;
  if (
    firstIndex < 0 ||
    secondIndex < 0 ||
    firstIndex >= weights.length ||
    secondIndex >= weights.length ||
    firstIndex === secondIndex ||
    totalHeight <= 0
  ) {
    return [...weights];
  }
  const safeMin = Math.min(minHeight, Math.floor(totalHeight / 2));
  const nextFirst = Math.max(safeMin, Math.min(totalHeight - safeMin, firstHeight + deltaY));
  const nextSecond = Math.max(1, totalHeight - nextFirst);
  const wA = weights[firstIndex] > 0 ? weights[firstIndex] : 1;
  const wB = weights[secondIndex] > 0 ? weights[secondIndex] : 1;
  const totalWeight = wA + wB;
  const next = [...weights];
  next[firstIndex] = totalWeight * (nextFirst / totalHeight);
  next[secondIndex] = totalWeight * (nextSecond / totalHeight);
  return next;
}

/** 独立滚动容器接近底部时是否应自动静默加载下一页历史提交（超过护栏上限或出错时转为手动点击）。 */
export function shouldAutoLoadHistoryPage(params: {
  hasCursor: boolean;
  loading: boolean;
  loadedCount: number;
  hasError: boolean;
  autoLimit?: number;
}): boolean {
  const { hasCursor, loading, loadedCount, hasError, autoLimit = HISTORY_AUTO_LOAD_LIMIT } = params;
  return hasCursor && !loading && !hasError && loadedCount < autoLimit;
}

export const DIFF_DRAWER_MIN_WIDTH = 420;
export const DIFF_DRAWER_FULL_SNAP_PX = 8;

/**
 * 将 Diff 抽屉的期望像素宽度转换为相对当前可用工作台宽度的安全占比（参考 VS Code SplitView / react-resizable-panels）：
 * - 取消 960px / 1600px 写死上限，窗口放大时按当前占比同步变宽；
 * - 接近满宽时吸附为 1（自动填满可用区），同时返回是否触达最小/最大边界供光标反馈使用。
 */
export function clampDiffDrawerRatio(params: {
  desiredPx: number;
  availablePx: number;
  minPx?: number;
  snapPx?: number;
}): { ratio: number; widthPx: number; boundary: 'none' | 'min' | 'max' } {
  const { desiredPx, availablePx, minPx = DIFF_DRAWER_MIN_WIDTH, snapPx = DIFF_DRAWER_FULL_SNAP_PX } = params;
  if (!Number.isFinite(availablePx) || availablePx <= 0) {
    return { ratio: 1, widthPx: 0, boundary: 'max' };
  }
  const safeMin = Math.min(minPx, availablePx);
  if (!Number.isFinite(desiredPx)) {
    return { ratio: 1, widthPx: availablePx, boundary: 'max' };
  }
  if (desiredPx <= safeMin) {
    const ratio = safeMin / availablePx;
    return {
      ratio: Number(ratio.toFixed(4)),
      widthPx: safeMin,
      boundary: safeMin >= availablePx ? 'max' : 'min',
    };
  }
  if (desiredPx >= availablePx - snapPx) {
    return { ratio: 1, widthPx: availablePx, boundary: 'max' };
  }
  return {
    ratio: Number((desiredPx / availablePx).toFixed(4)),
    widthPx: desiredPx,
    boundary: 'none',
  };
}

/** 键盘左右方向键微调 Diff 抽屉比例：自动按抽屉滑出方向（左侧/右侧）统一“往外推更宽、往里收更窄”的直觉。 */
export function stepDiffDrawerRatio(params: {
  ratio: number;
  availablePx: number;
  origin: 'left' | 'right';
  key: 'ArrowLeft' | 'ArrowRight';
  stepPx?: number;
  minPx?: number;
}): number {
  const { ratio, availablePx, origin, key, stepPx = 32, minPx = DIFF_DRAWER_MIN_WIDTH } = params;
  if (!Number.isFinite(availablePx) || availablePx <= 0) return 1;
  const dir = (key === 'ArrowRight' ? 1 : -1) * (origin === 'left' ? 1 : -1);
  const currentPx = Math.max(Math.min(minPx, availablePx), Math.min(availablePx, ratio * availablePx));
  return clampDiffDrawerRatio({
    desiredPx: currentPx + dir * stepPx,
    availablePx,
    minPx,
    snapPx: 0,
  }).ratio;
}

export const COMPOSER_DEFAULT_HEIGHT = 76;
export const COMPOSER_MIN_HEIGHT = 68;
export const COMPOSER_MIN_SCROLL_HEIGHT = 140;

/**
 * 计算底部停靠提交消息输入框的最大可用高度：
 * 用当前文件列表可视高度与输入框高度之和，扣掉文件区保底高度，避免挤压文件列表或产生嵌套滚动条。
 */
export function resolveComposerMaxHeight(params: {
  scrollHeight: number;
  textareaHeight: number;
  minHeight?: number;
  minScrollHeight?: number;
}): number {
  const {
    scrollHeight,
    textareaHeight,
    minHeight = COMPOSER_MIN_HEIGHT,
    minScrollHeight = COMPOSER_MIN_SCROLL_HEIGHT,
  } = params;
  if (!Number.isFinite(scrollHeight) || !Number.isFinite(textareaHeight)) {
    return minHeight;
  }
  const sharedBudget = Math.max(0, scrollHeight) + Math.max(0, textareaHeight);
  return Math.max(minHeight, Math.floor(sharedBudget - minScrollHeight));
}

/** 将提交消息输入框的期望高度夹紧在 `[minPx, maxPx]` 内，并返回触达边界状态用于单向光标反馈。 */
export function clampComposerHeight(params: { desiredPx: number; maxPx: number; minPx?: number }): {
  heightPx: number;
  boundary: 'none' | 'min' | 'max';
} {
  const { desiredPx, maxPx, minPx = COMPOSER_MIN_HEIGHT } = params;
  const safeMin = Math.max(1, Math.round(minPx));
  const safeMax = Number.isFinite(maxPx) ? Math.max(safeMin, Math.floor(maxPx)) : safeMin;
  if (safeMax <= safeMin) {
    return { heightPx: safeMin, boundary: 'none' };
  }
  if (!Number.isFinite(desiredPx) || desiredPx <= safeMin) {
    return { heightPx: safeMin, boundary: 'min' };
  }
  if (desiredPx >= safeMax) {
    return { heightPx: safeMax, boundary: 'max' };
  }
  return { heightPx: Math.round(desiredPx), boundary: 'none' };
}

/** 键盘微调底部提交消息输入框高度：上箭头增高（顶边上移）、下箭头收缩（顶边下移），Home/End 直达极值。 */
export function stepComposerHeight(params: {
  currentPx: number;
  maxPx: number;
  key: 'ArrowUp' | 'ArrowDown' | 'Home' | 'End';
  stepPx?: number;
  minPx?: number;
}): number {
  const { currentPx, maxPx, key, stepPx = 16, minPx = COMPOSER_MIN_HEIGHT } = params;
  const safeMin = Math.max(1, Math.round(minPx));
  const safeMax = Number.isFinite(maxPx) ? Math.max(safeMin, Math.floor(maxPx)) : safeMin;
  if (key === 'Home') return safeMin;
  if (key === 'End') return safeMax;
  const base = Number.isFinite(currentPx) ? currentPx : safeMin;
  const delta = key === 'ArrowUp' ? stepPx : -stepPx;
  return clampComposerHeight({
    desiredPx: base + delta,
    maxPx: safeMax,
    minPx: safeMin,
  }).heightPx;
}

/** 维护同批次报告的 LRU 保活 ID 列表：仅保留仍属于当前批次的已访问报告，上限外淘汰最久未看的项。 */
export function touchReportKeepAlive(
  current: readonly string[],
  activeId: string | null,
  allowedIds: ReadonlySet<string> | null,
  maxCount = 6,
): string[] {
  const filtered = allowedIds ? current.filter((id) => allowedIds.has(id)) : [];
  if (!activeId || (allowedIds && !allowedIds.has(activeId))) {
    if (filtered.length === current.length && filtered.every((id, idx) => id === current[idx])) {
      return current as string[];
    }
    return filtered;
  }
  const withoutActive = filtered.filter((id) => id !== activeId);
  const next = [...withoutActive, activeId].slice(-Math.max(1, maxCount));
  if (next.length === current.length && next.every((id, idx) => id === current[idx])) {
    return current as string[];
  }
  return next;
}

export type SidebarTabId = 'files' | 'commit' | 'history' | 'reports';

export type SidebarStatusSummary =
  | { kind: 'files' }
  | { kind: 'commit'; staged: number; unstaged: number }
  | { kind: 'history'; repoCount: number }
  | { kind: 'reports'; reportCount: number };

/**
 * 解析底部状态栏中的侧栏上下文摘要：
 * - 未打开工作区或侧栏折叠时返回 null，避免泄露不可见面板的过时局部统计；
 * - 提交/历史面板在无 Git 仓库时返回 null，避免与左侧 Git/文件夹状态按钮文案重复。
 */
export function resolveSidebarStatusSummary(params: {
  activeWorkspaceId: string;
  collapsed: boolean;
  sidebar: SidebarTabId;
  hasGitRepos: boolean;
  stagedCount: number;
  unstagedCount: number;
  repoCount: number;
  reportCount: number;
}): SidebarStatusSummary | null {
  if (!params.activeWorkspaceId || params.collapsed) return null;
  if (params.sidebar === 'files') return { kind: 'files' };
  if (params.sidebar === 'commit') {
    return params.hasGitRepos
      ? { kind: 'commit', staged: params.stagedCount, unstaged: params.unstagedCount }
      : null;
  }
  if (params.sidebar === 'history') {
    return params.hasGitRepos ? { kind: 'history', repoCount: params.repoCount } : null;
  }
  return { kind: 'reports', reportCount: params.reportCount };
}
