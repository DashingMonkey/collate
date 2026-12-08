import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent as ReactFocusEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import {
  Check,
  ChevronRight,
  Copy,
  Eye,
  File,
  FileCode2,
  FileJson,
  FileText,
  Folder,
  FolderGit2,
  FolderOpen,
  GitBranch,
  Image as ImageIcon,
  Link2,
  Minus,
  Plus,
  Replace,
  ShieldCheck,
  X,
} from 'lucide-react';
import { formatAppError } from '../../shared/i18n';
import type {
  CodebaseReviewSelection,
  FileNode,
  PreviewTarget,
  Repository,
  RepositoryStatus,
} from '../../shared/types';
import { i18n } from '../i18n';
import { ScrollArea } from './ScrollArea';
import {
  animatePopoverEnter,
  animatePopoverExit,
  cancelAnimations,
  finishAnimations,
  usePresence,
} from '../motion';
import { call, useApp } from '../state';
import {
  applyMultiSelect,
  buildExplorerGitDecorations,
  findRepoAtWorkspaceDir,
  normalizeRelPath,
  positionContextMenu,
  resolveShiftAnchor,
  resolveWorkspaceNodeTargets,
  scopeCoverageForTargets,
  shouldSuppressPreviewOnClick,
  splitDisplayPath,
  type ExplorerGitDecoration,
  type ExplorerScopeTarget,
  type ScopeCoverageState,
} from '../workbench';

const ROOT_KEY = '__root__';
const SEARCH_DEBOUNCE_MS = 160;

function scopeTargetsEqual(a: readonly ExplorerScopeTarget[], b: readonly ExplorerScopeTarget[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i];
    const y = b[i];
    if (
      x.repoId !== y.repoId ||
      x.repoName !== y.repoName ||
      (x.targetKind ?? 'repository') !== (y.targetKind ?? 'repository') ||
      x.path !== y.path ||
      x.kind !== y.kind
    ) {
      return false;
    }
  }
  return true;
}

interface ExplorerRow {
  node: FileNode;
  normPath: string;
  depth: number;
  parentKey: string | null;
  repoRoot: Repository | null;
  repoBranch?: string;
  targets: ExplorerScopeTarget[];
  reviewable: boolean;
  coverage: ScopeCoverageState;
  gitDeco?: ExplorerGitDecoration;
}

interface SelectedEntry {
  node: FileNode;
  normPath: string;
  targets: ExplorerScopeTarget[];
}

interface ContextMenuState {
  row: ExplorerRow;
  x: number;
  y: number;
}

export interface FileExplorerProps {
  workspaceId: string;
  workspaceName: string;
  workspaceRoot: string;
  gitAvailable: boolean;
  repositories: Repository[];
  reposLoading?: boolean;
  reposLoaded?: boolean;
  statuses: Record<string, RepositoryStatus>;
  platform: string;
  showIgnored: boolean;
  query: string;
  preview: PreviewTarget | null;
  reviewRepos: CodebaseReviewSelection[];
  refreshToken: number;
  collapseAllToken: number;
  open: (target: PreviewTarget) => void;
  closePreview: (restoreFocus?: boolean) => void;
  onAddScopeTargets: (targets: ExplorerScopeTarget[], options?: { replace?: boolean }) => boolean | void;
  onRemoveScopeTargets: (targets: ExplorerScopeTarget[]) => void;
  onOpenScopeReady: () => void;
  onHasExpandedChange?: (hasExpanded: boolean) => void;
}

const CODE_EXTS = new Set([
  'ts',
  'tsx',
  'mts',
  'cts',
  'js',
  'jsx',
  'mjs',
  'cjs',
  'rs',
  'go',
  'py',
  'java',
  'kt',
  'kts',
  'swift',
  'c',
  'h',
  'cc',
  'cpp',
  'cxx',
  'hpp',
  'cs',
  'rb',
  'php',
  'vue',
  'svelte',
  'astro',
  'css',
  'scss',
  'less',
  'html',
  'htm',
  'xml',
  'sql',
  'sh',
  'bash',
  'zsh',
  'ps1',
  'graphql',
  'gql',
  'proto',
]);
const CONFIG_EXTS = new Set(['json', 'jsonc', 'yml', 'yaml', 'toml', 'ini', 'cfg', 'lock']);
const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'ico', 'icns', 'bmp']);
const DOC_EXTS = new Set(['md', 'mdx', 'txt', 'rst']);

function NodeIcon({
  node,
  expanded,
  isRepoRoot,
}: {
  node: FileNode;
  expanded: boolean;
  isRepoRoot: boolean;
}) {
  if (node.symlink) return <Link2 size={13} className="explorer-ic is-symlink" />;
  if (node.directory) {
    if (isRepoRoot) return <FolderGit2 size={14} className="explorer-ic is-repo" />;
    return expanded ? (
      <FolderOpen size={14} className="explorer-ic is-dir open" />
    ) : (
      <Folder size={14} className="explorer-ic is-dir" />
    );
  }
  const lower = node.name.toLowerCase();
  const ext = lower.includes('.') ? (lower.split('.').pop() ?? '') : '';
  if (CODE_EXTS.has(ext) || lower === 'dockerfile' || lower === 'makefile') {
    return <FileCode2 size={13} className="explorer-ic is-code" />;
  }
  if (CONFIG_EXTS.has(ext)) {
    return <FileJson size={13} className="explorer-ic is-config" />;
  }
  if (IMAGE_EXTS.has(ext)) {
    return <ImageIcon size={13} className="explorer-ic is-image" />;
  }
  if (DOC_EXTS.has(ext)) {
    return <FileText size={13} className="explorer-ic is-doc" />;
  }
  return <File size={13} className="explorer-ic" />;
}

function gitDecoGlyph(deco: ExplorerGitDecoration): string {
  if (deco === 'conflict') return '!';
  if (deco === 'untracked') return 'U';
  if (deco === 'added') return 'A';
  return 'M';
}

export function FileExplorer({
  workspaceId,
  workspaceName,
  workspaceRoot,
  gitAvailable,
  repositories,
  reposLoading = false,
  reposLoaded = true,
  statuses,
  platform,
  showIgnored,
  query,
  preview,
  reviewRepos,
  refreshToken,
  collapseAllToken,
  open,
  closePreview,
  onAddScopeTargets,
  onRemoveScopeTargets,
  onOpenScopeReady,
  onHasExpandedChange,
}: FileExplorerProps) {
  const { t } = useTranslation(['workbench', 'common']);
  const treeId = useId();
  const [childrenByKey, setChildrenByKey] = useState<Record<string, FileNode[]>>({});
  const [expandedKeys, setExpandedKeys] = useState<Set<string>>(() => new Set());
  const [loadingKeys, setLoadingKeys] = useState<Set<string>>(() => new Set());
  const [dirErrors, setDirErrors] = useState<Record<string, string>>({});
  const [rootLoading, setRootLoading] = useState(() => Boolean(workspaceId));
  const [rootError, setRootError] = useState<string | null>(null);

  const [searchItems, setSearchItems] = useState<FileNode[]>([]);
  const [searchTruncated, setSearchTruncated] = useState(false);
  const [searchLoading, setSearchLoading] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [searchResultKey, setSearchResultKey] = useState('');

  const [selection, setSelection] = useState<{
    map: Map<string, SelectedEntry>;
    anchor: string | null;
  }>(() => ({ map: new Map(), anchor: null }));
  const [focusedKey, setFocusedKey] = useState<string | null>(null);
  const [menu, setMenu] = useState<ContextMenuState | null>(null);
  const [lastMenu, setLastMenu] = useState<ContextMenuState | null>(null);

  const listRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const loadGenRef = useRef(0);
  const dirLoadGenRef = useRef<Map<string, number>>(new Map());
  const searchGenRef = useRef(0);
  const lastSearchKeyRef = useRef('');
  const expandedKeysRef = useRef<Set<string>>(expandedKeys);
  const ctrlMouseDownRef = useRef<{
    key: string;
    handledContextMenu: boolean;
    handledClick: boolean;
  } | null>(null);
  const prevWorkspaceRef = useRef(workspaceId);
  const prevCollapseTokenRef = useRef(collapseAllToken);

  expandedKeysRef.current = expandedKeys;

  const trimmedQuery = query.trim();
  const isSearchMode = trimmedQuery.length > 0;
  const activeSearchKey =
    workspaceId && trimmedQuery ? `${workspaceId}\0${trimmedQuery}\0${showIgnored ? '1' : '0'}` : '';
  const isSearchStale = isSearchMode && searchResultKey !== activeSearchKey;

  useEffect(() => {
    onHasExpandedChange?.(expandedKeys.size > 0);
  }, [expandedKeys.size, onHasExpandedChange]);

  const menuPresence = usePresence(Boolean(menu));
  useEffect(() => {
    if (menu) setLastMenu(menu);
  }, [menu]);
  useLayoutEffect(() => {
    if (!menuPresence.mounted || !menuRef.current) return;
    let disposed = false;
    if (menu) {
      const anims = animatePopoverEnter(menuRef.current);
      return () => {
        disposed = true;
        cancelAnimations(anims);
      };
    }
    const anims = animatePopoverExit(menuRef.current);
    if (anims.length === 0) {
      menuPresence.finishExit();
      return;
    }
    void finishAnimations(anims).then(() => {
      if (!disposed) menuPresence.finishExit();
    });
    return () => {
      disposed = true;
      cancelAnimations(anims);
    };
  }, [menu, menuPresence.mounted, menuPresence.finishExit]);

  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenu(null);
    };
    window.addEventListener('click', close);
    window.addEventListener('scroll', close, true);
    window.addEventListener('resize', close);
    document.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
      document.removeEventListener('keydown', onKey);
    };
  }, [menu]);

  const loadDirectory = useCallback(
    async (wsId: string, dirKey: string | null, ignored: boolean, gen: number) => {
      const mapKey = dirKey ?? ROOT_KEY;
      const dirGen = (dirLoadGenRef.current.get(mapKey) ?? 0) + 1;
      dirLoadGenRef.current.set(mapKey, dirGen);
      if (dirKey === null) {
        setRootLoading(true);
        setRootError(null);
      } else {
        setLoadingKeys((prev) => {
          const next = new Set(prev);
          next.add(dirKey);
          return next;
        });
        setDirErrors((prev) => {
          if (!(dirKey in prev)) return prev;
          const next = { ...prev };
          delete next[dirKey];
          return next;
        });
      }
      try {
        const items = await call(
          window.collate.files.list({
            workspaceId: wsId,
            ...(dirKey ? { pathKey: dirKey } : {}),
            showIgnored: ignored,
          }),
        );
        if (loadGenRef.current !== gen || dirLoadGenRef.current.get(mapKey) !== dirGen) return;
        setChildrenByKey((prev) => ({ ...prev, [mapKey]: items }));
      } catch (err) {
        if (loadGenRef.current !== gen || dirLoadGenRef.current.get(mapKey) !== dirGen) return;
        const msg = formatAppError(err, i18n.t);
        if (dirKey === null) {
          setRootError(msg);
        } else {
          setDirErrors((prev) => ({ ...prev, [dirKey]: msg }));
        }
      } finally {
        if (loadGenRef.current === gen && dirLoadGenRef.current.get(mapKey) === dirGen) {
          if (dirKey === null) {
            setRootLoading(false);
          } else {
            setLoadingKeys((prev) => {
              if (!prev.has(dirKey)) return prev;
              const next = new Set(prev);
              next.delete(dirKey);
              return next;
            });
          }
        }
      }
    },
    [],
  );

  // 工作空间切换时重置树与多选；同工作空间切换 showIgnored 或手动刷新时保留已展开目录并作废已折叠缓存。
  useEffect(() => {
    const gen = ++loadGenRef.current;
    const workspaceChanged = prevWorkspaceRef.current !== workspaceId;
    prevWorkspaceRef.current = workspaceId;

    if (!workspaceId) {
      dirLoadGenRef.current.clear();
      setChildrenByKey({});
      setExpandedKeys(new Set());
      setLoadingKeys(new Set());
      setDirErrors({});
      setRootLoading(false);
      setRootError(null);
      setSelection({ map: new Map(), anchor: null });
      setFocusedKey(null);
      setMenu(null);
      return;
    }

    if (workspaceChanged) {
      dirLoadGenRef.current.clear();
      setChildrenByKey({});
      setExpandedKeys(new Set());
      setLoadingKeys(new Set());
      setDirErrors({});
      setSelection({ map: new Map(), anchor: null });
      setFocusedKey(null);
      setMenu(null);
      void loadDirectory(workspaceId, null, showIgnored, gen);
      return;
    }

    const keysToReload = [...expandedKeysRef.current];
    const activeReloadSet = new Set(keysToReload);
    // 清理已折叠目录的过期缓存、错误与在途加载态，保留当前展开项的旧视图直到新数据就绪以避免闪白。
    setChildrenByKey((prev) => {
      const kept: Record<string, FileNode[]> = {};
      if (prev[ROOT_KEY]) kept[ROOT_KEY] = prev[ROOT_KEY];
      for (const key of keysToReload) {
        if (prev[key]) kept[key] = prev[key];
      }
      return kept;
    });
    setDirErrors((prev) => {
      let changed = false;
      const kept: Record<string, string> = {};
      for (const [k, v] of Object.entries(prev)) {
        if (activeReloadSet.has(k)) kept[k] = v;
        else changed = true;
      }
      return changed ? kept : prev;
    });
    setLoadingKeys((prev) => {
      if (prev.size === 0) return prev;
      let changed = false;
      const kept = new Set<string>();
      for (const k of prev) {
        if (activeReloadSet.has(k)) kept.add(k);
        else changed = true;
      }
      return changed ? kept : prev;
    });
    void loadDirectory(workspaceId, null, showIgnored, gen);
    for (const key of keysToReload) {
      void loadDirectory(workspaceId, key, showIgnored, gen);
    }
  }, [workspaceId, showIgnored, refreshToken, loadDirectory]);

  useEffect(() => {
    if (collapseAllToken === prevCollapseTokenRef.current) return;
    prevCollapseTokenRef.current = collapseAllToken;
    setExpandedKeys(new Set());
  }, [collapseAllToken]);

  // 全工作区搜索（支持匹配折叠目录内的文件与文件夹）。
  useEffect(() => {
    const gen = ++searchGenRef.current;
    if (!workspaceId || !trimmedQuery) {
      lastSearchKeyRef.current = '';
      setSearchItems([]);
      setSearchTruncated(false);
      setSearchLoading(false);
      setSearchError(null);
      setSearchResultKey('');
      return;
    }
    const keyChanged = lastSearchKeyRef.current !== activeSearchKey;
    lastSearchKeyRef.current = activeSearchKey;
    if (keyChanged) {
      setSearchItems([]);
      setSearchTruncated(false);
    }
    setSearchLoading(true);
    setSearchError(null);
    const timer = window.setTimeout(() => {
      void call(
        window.collate.files.search({
          workspaceId,
          query: trimmedQuery,
          showIgnored,
          limit: 150,
        }),
      )
        .then((res) => {
          if (searchGenRef.current !== gen) return;
          setSearchItems(res.items);
          setSearchTruncated(res.truncated);
          setSearchResultKey(activeSearchKey);
          setSearchLoading(false);
        })
        .catch((err) => {
          if (searchGenRef.current !== gen) return;
          setSearchError(formatAppError(err, i18n.t));
          setSearchResultKey(activeSearchKey);
          setSearchLoading(false);
        });
    }, SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [workspaceId, trimmedQuery, showIgnored, refreshToken, activeSearchKey]);

  const effectiveRepos = useMemo(() => (gitAvailable ? repositories : []), [gitAvailable, repositories]);
  // 冷启动或首次仓库列表尚未成功拉回前不提前按“无仓库普通文件夹”兜底，防止把 Git 仓库文件误解析成 targetKind='workspace'。
  const reposPending = gitAvailable && (reposLoading || !reposLoaded) && effectiveRepos.length === 0;

  const gitDecorations = useMemo(
    () => buildExplorerGitDecorations(workspaceRoot, effectiveRepos, statuses, platform),
    [workspaceRoot, effectiveRepos, statuses, platform],
  );

  const singleRootRepo = useMemo(
    () => findRepoAtWorkspaceDir(workspaceRoot, effectiveRepos, '', platform),
    [workspaceRoot, effectiveRepos, platform],
  );

  const rootScopeTargets = useMemo<ExplorerScopeTarget[]>(() => {
    if (singleRootRepo) {
      return [{ repoId: singleRootRepo.id, repoName: singleRootRepo.displayName, path: '', kind: 'repo' }];
    }
    if (!reposPending && effectiveRepos.length === 0 && workspaceId) {
      return [
        {
          repoId: workspaceId,
          repoName: workspaceName || workspaceId,
          targetKind: 'workspace',
          path: '',
          kind: 'repo',
        },
      ];
    }
    return [];
  }, [singleRootRepo, reposPending, effectiveRepos.length, workspaceId, workspaceName]);

  const rootScopeCoverage = useMemo(
    () => scopeCoverageForTargets(reviewRepos, rootScopeTargets, platform),
    [reviewRepos, rootScopeTargets, platform],
  );

  const buildRow = useCallback(
    (node: FileNode, depth: number, parentKey: string | null): ExplorerRow => {
      const normPath = normalizeRelPath(node.displayPath);
      const decoKey = platform === 'win32' ? normPath.toLowerCase() : normPath;
      const repoRoot = node.directory
        ? findRepoAtWorkspaceDir(workspaceRoot, effectiveRepos, normPath, platform)
        : null;
      const targets =
        node.symlink || node.ignored || reposPending
          ? []
          : resolveWorkspaceNodeTargets({
              workspaceRoot,
              workspaceId,
              workspaceName,
              gitAvailable,
              repositories: effectiveRepos,
              displayPath: normPath,
              isDirectory: node.directory,
              platform,
            });
      const reviewable = targets.length > 0 && !node.ignored && !node.symlink;
      const coverage = reviewable ? scopeCoverageForTargets(reviewRepos, targets, platform) : 'none';
      const gitDeco = node.directory ? gitDecorations.dirs.get(decoKey) : gitDecorations.files.get(decoKey);
      return {
        node,
        normPath,
        depth,
        parentKey,
        repoRoot,
        repoBranch: repoRoot ? statuses[repoRoot.id]?.branchName : undefined,
        targets,
        reviewable,
        coverage,
        gitDeco,
      };
    },
    [
      workspaceRoot,
      workspaceId,
      workspaceName,
      gitAvailable,
      effectiveRepos,
      reposPending,
      platform,
      reviewRepos,
      gitDecorations,
      statuses,
    ],
  );

  const visibleRows = useMemo<ExplorerRow[]>(() => {
    if (isSearchMode) {
      return isSearchStale ? [] : searchItems.map((node) => buildRow(node, 0, null));
    }
    const out: ExplorerRow[] = [];
    const walk = (parentMapKey: string, depth: number, parentNodeKey: string | null) => {
      const nodes = childrenByKey[parentMapKey];
      if (!nodes) return;
      for (const node of nodes) {
        out.push(buildRow(node, depth, parentNodeKey));
        if (node.directory && !node.symlink && expandedKeys.has(node.pathKey)) {
          walk(node.pathKey, depth + 1, node.pathKey);
        }
      }
    };
    walk(ROOT_KEY, 0, null);
    return out;
  }, [isSearchMode, isSearchStale, searchItems, childrenByKey, expandedKeys, buildRow]);

  const rowByKey = useMemo(() => {
    const map = new Map<string, ExplorerRow>();
    for (const row of visibleRows) map.set(row.node.pathKey, row);
    return map;
  }, [visibleRows]);

  const orderedReviewableKeys = useMemo(
    () => visibleRows.filter((row) => row.reviewable).map((row) => row.node.pathKey),
    [visibleRows],
  );

  const selectedMap = selection.map;
  const selectedKeys = useMemo(() => new Set(selectedMap.keys()), [selectedMap]);

  const activePreviewKey =
    preview?.kind === 'working' && preview.workspaceId === workspaceId ? preview.pathKey : null;

  // 若仓库拓扑或 Git 状态变化，刷新暂选条目的归属目标，并清理已不可审查的条目。
  useEffect(() => {
    if (reposPending) return;
    setSelection((prev) => {
      if (prev.map.size === 0) return prev;
      let changed = false;
      const next = new Map<string, SelectedEntry>();
      for (const [key, entry] of prev.map) {
        const refreshedTargets = resolveWorkspaceNodeTargets({
          workspaceRoot,
          workspaceId,
          workspaceName,
          gitAvailable,
          repositories: effectiveRepos,
          displayPath: entry.normPath,
          isDirectory: entry.node.directory,
          platform,
        });
        if (refreshedTargets.length === 0) {
          changed = true;
          continue;
        }
        if (!scopeTargetsEqual(entry.targets, refreshedTargets)) {
          changed = true;
        }
        next.set(key, { ...entry, targets: refreshedTargets });
      }
      return changed
        ? { map: next, anchor: prev.anchor && next.has(prev.anchor) ? prev.anchor : null }
        : prev;
    });
  }, [reposPending, workspaceRoot, workspaceId, workspaceName, gitAvailable, effectiveRepos, platform]);

  const clearSelection = useCallback(() => {
    setSelection((prev) => (prev.map.size === 0 ? prev : { map: new Map(), anchor: null }));
  }, []);

  const toggleDirectory = useCallback(
    (node: FileNode) => {
      if (!node.directory || node.symlink || !workspaceId) return;
      const isExpanded = expandedKeysRef.current.has(node.pathKey);
      if (isExpanded) {
        const toCollapse = new Set<string>([node.pathKey]);
        const stack: string[] = [node.pathKey];
        while (stack.length > 0) {
          const currentKey = stack.pop()!;
          const kids = childrenByKey[currentKey];
          if (!kids) continue;
          for (const child of kids) {
            if (child.directory && !toCollapse.has(child.pathKey)) {
              toCollapse.add(child.pathKey);
              stack.push(child.pathKey);
            }
          }
        }
        setExpandedKeys((prev) => {
          const next = new Set(prev);
          for (const key of toCollapse) next.delete(key);
          return next;
        });
        return;
      }
      setExpandedKeys((prev) => {
        const next = new Set(prev);
        next.add(node.pathKey);
        return next;
      });
      if (!(node.pathKey in childrenByKey)) {
        void loadDirectory(workspaceId, node.pathKey, showIgnored, loadGenRef.current);
      }
    },
    [workspaceId, childrenByKey, showIgnored, loadDirectory],
  );

  const previewFile = useCallback(
    (row: ExplorerRow) => {
      if (row.node.directory || !workspaceId) return;
      open({
        kind: 'working',
        workspaceId,
        pathKey: row.node.pathKey,
        title: row.normPath,
        position: 'drawer',
        origin: 'left',
      });
    },
    [workspaceId, open],
  );

  const applyRowMultiSelect = useCallback(
    (row: ExplorerRow, modifiers: { shift: boolean; toggle: boolean }, closeDrawer = false) => {
      if (!row.reviewable) return;
      if (closeDrawer && preview) closePreview();
      setFocusedKey(row.node.pathKey);
      setSelection((prev) => {
        const prevKeys = new Set(prev.map.keys());
        const baseAnchor = resolveShiftAnchor(
          orderedReviewableKeys,
          prev.anchor,
          focusedKey && rowByKey.get(focusedKey)?.reviewable ? focusedKey : activePreviewKey,
        );
        const res = applyMultiSelect(
          orderedReviewableKeys,
          prevKeys,
          baseAnchor,
          row.node.pathKey,
          modifiers,
        );
        const next = new Map<string, SelectedEntry>();
        for (const k of res.selected) {
          const visible = rowByKey.get(k);
          if (visible && visible.reviewable) {
            next.set(k, { node: visible.node, normPath: visible.normPath, targets: visible.targets });
          } else {
            const existing = prev.map.get(k);
            if (existing) next.set(k, existing);
          }
        }
        return { map: next, anchor: res.anchor };
      });
    },
    [orderedReviewableKeys, focusedKey, activePreviewKey, rowByKey, preview, closePreview],
  );

  const selectedEntries = useMemo(() => [...selectedMap.values()], [selectedMap]);
  const selectedAllTargets = useMemo(
    () => selectedEntries.flatMap((entry) => entry.targets),
    [selectedEntries],
  );
  const selectedStats = useMemo(() => {
    let dirs = 0;
    let files = 0;
    for (const entry of selectedEntries) {
      if (entry.node.directory) dirs += 1;
      else files += 1;
    }
    return { total: selectedEntries.length, dirs, files };
  }, [selectedEntries]);

  const anySelectedInScope = useMemo(
    () =>
      selectedEntries.some(
        (entry) => scopeCoverageForTargets(reviewRepos, entry.targets, platform) === 'exact',
      ),
    [selectedEntries, reviewRepos, platform],
  );

  const totalScopeItems = useMemo(
    () => reviewRepos.reduce((sum, r) => sum + (r.paths.length > 0 ? r.paths.length : 1), 0),
    [reviewRepos],
  );

  const scrollRowIntoView = useCallback((pathKey: string) => {
    const escapedKey =
      typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
        ? CSS.escape(pathKey)
        : pathKey.replace(/["\\]/g, '\\$&');
    listRef.current
      ?.querySelector<HTMLElement>(`[data-explorer-key="${escapedKey}"]`)
      ?.scrollIntoView({ block: 'nearest' });
  }, []);

  const handleTreeKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLDivElement>) => {
      if (e.key === 'Escape') {
        if (selectedMap.size > 0) {
          e.preventDefault();
          e.stopPropagation();
          clearSelection();
        }
        return;
      }
      if (visibleRows.length === 0) return;
      const curIdx = focusedKey ? visibleRows.findIndex((r) => r.node.pathKey === focusedKey) : -1;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        const delta = e.key === 'ArrowDown' ? 1 : -1;
        const nextIdx =
          curIdx < 0
            ? delta > 0
              ? 0
              : visibleRows.length - 1
            : Math.max(0, Math.min(visibleRows.length - 1, curIdx + delta));
        const nextRow = visibleRows[nextIdx];
        if (!nextRow) return;
        setFocusedKey(nextRow.node.pathKey);
        if (e.shiftKey && nextRow.reviewable) {
          applyRowMultiSelect(nextRow, { shift: true, toggle: false });
        }
        scrollRowIntoView(nextRow.node.pathKey);
        return;
      }
      const curRow = curIdx >= 0 ? visibleRows[curIdx] : null;
      if (!curRow) return;
      if (e.key === 'ArrowRight' && !isSearchMode && curRow.node.directory && !curRow.node.symlink) {
        e.preventDefault();
        if (!expandedKeys.has(curRow.node.pathKey)) {
          toggleDirectory(curRow.node);
        } else if (visibleRows[curIdx + 1]?.parentKey === curRow.node.pathKey) {
          const childKey = visibleRows[curIdx + 1].node.pathKey;
          setFocusedKey(childKey);
          scrollRowIntoView(childKey);
        }
        return;
      }
      if (e.key === 'ArrowLeft' && !isSearchMode) {
        e.preventDefault();
        if (curRow.node.directory && expandedKeys.has(curRow.node.pathKey)) {
          toggleDirectory(curRow.node);
        } else if (curRow.parentKey) {
          setFocusedKey(curRow.parentKey);
          scrollRowIntoView(curRow.parentKey);
        }
        return;
      }
      if (e.key === 'Enter') {
        e.preventDefault();
        if (curRow.node.directory) {
          if (!isSearchMode) toggleDirectory(curRow.node);
        } else {
          previewFile(curRow);
        }
        return;
      }
      if (e.key === ' ') {
        e.preventDefault();
        if (curRow.reviewable) {
          applyRowMultiSelect(curRow, { shift: e.shiftKey, toggle: true });
        }
      }
    },
    [
      selectedMap.size,
      clearSelection,
      visibleRows,
      focusedKey,
      isSearchMode,
      expandedKeys,
      toggleDirectory,
      previewFile,
      applyRowMultiSelect,
      scrollRowIntoView,
    ],
  );

  const rootNodes = childrenByKey[ROOT_KEY];
  const rowsRendered = isSearchMode
    ? !(isSearchStale || (searchLoading && searchItems.length === 0) || searchError) && visibleRows.length > 0
    : !(rootLoading && !rootNodes) &&
      !rootError &&
      Boolean(rootNodes && rootNodes.length > 0) &&
      visibleRows.length > 0;
  const focusedRowIndex =
    rowsRendered && focusedKey ? visibleRows.findIndex((r) => r.node.pathKey === focusedKey) : -1;
  const activeDescendantId = focusedRowIndex >= 0 ? `${treeId}-row-${focusedRowIndex}` : undefined;

  const handleTreeFocus = useCallback(
    (e: ReactFocusEvent<HTMLDivElement>) => {
      if (e.target !== e.currentTarget || !rowsRendered) return;
      if (!e.currentTarget.matches(':focus-visible')) return;
      const nextKey =
        focusedKey && rowByKey.has(focusedKey)
          ? focusedKey
          : activePreviewKey && rowByKey.has(activePreviewKey)
            ? activePreviewKey
            : visibleRows[0].node.pathKey;
      if (nextKey !== focusedKey) setFocusedKey(nextKey);
      scrollRowIntoView(nextKey);
    },
    [rowsRendered, focusedKey, rowByKey, activePreviewKey, visibleRows, scrollRowIntoView],
  );
  const hasAnySelection = selectedMap.size > 0;
  const showRootHead = !isSearchMode && rootScopeTargets.length > 0;
  const isWorkspaceRootHead = !singleRootRepo && rootScopeTargets.length > 0;
  const scopeBannerSummary = useMemo(() => {
    if (reviewRepos.length === 0) return '';
    const allWorkspace = reviewRepos.every((r) => r.targetKind === 'workspace');
    if (allWorkspace) {
      if (reviewRepos.length === 1 && reviewRepos[0].paths.length === 0) {
        return t('workbench:explorer.currentScopeWholeWorkspace');
      }
      return t('workbench:explorer.currentScopeWorkspaceItems', { items: totalScopeItems });
    }
    const hasWorkspace = reviewRepos.some((r) => r.targetKind === 'workspace');
    if (hasWorkspace) {
      return t('workbench:explorer.currentScopeMixed', {
        items: totalScopeItems,
        targets: reviewRepos.length,
      });
    }
    return t('workbench:explorer.currentScopeSummary', {
      repos: reviewRepos.length,
      items: totalScopeItems,
    });
  }, [reviewRepos, totalScopeItems, t]);

  return (
    <div className="explorer-root">
      {showRootHead && (
        <div className="explorer-ws-head">
          {singleRootRepo ? (
            <FolderGit2 size={13} className="explorer-ic is-repo" />
          ) : (
            <Folder size={13} className="explorer-ic is-dir" />
          )}
          <span className="explorer-ws-name" title={workspaceName}>
            {singleRootRepo ? singleRootRepo.displayName : workspaceName}
          </span>
          {singleRootRepo && statuses[singleRootRepo.id]?.branchName && (
            <span className="repo-branch" title={statuses[singleRootRepo.id]?.branchName}>
              <GitBranch size={10} />
              <span>{statuses[singleRootRepo.id]?.branchName}</span>
            </span>
          )}
          <span className="spacer" />
          <button
            type="button"
            className={`explorer-root-scope-btn ${rootScopeCoverage === 'exact' ? 'in-scope' : rootScopeCoverage === 'partial' ? 'partial' : ''}`}
            title={
              isWorkspaceRootHead
                ? rootScopeCoverage === 'exact'
                  ? t('workbench:explorer.removeWorkspaceFromScope')
                  : t('workbench:explorer.addWholeWorkspaceToScope')
                : rootScopeCoverage === 'exact'
                  ? t('workbench:explorer.removeRepoFromScope')
                  : t('workbench:explorer.addWholeRepoToScope')
            }
            onClick={() => {
              if (rootScopeCoverage === 'exact') {
                onRemoveScopeTargets(rootScopeTargets);
              } else {
                onAddScopeTargets(rootScopeTargets);
              }
            }}
          >
            {rootScopeCoverage === 'exact' ? <Check size={11} /> : <Plus size={11} />}
            <span>
              {isWorkspaceRootHead
                ? rootScopeCoverage === 'exact'
                  ? t('workbench:explorer.wholeWorkspaceInScope')
                  : t('workbench:explorer.addWholeWorkspace')
                : rootScopeCoverage === 'exact'
                  ? t('workbench:explorer.wholeRepoInScope')
                  : t('workbench:explorer.addWholeRepo')}
            </span>
          </button>
        </div>
      )}

      <ScrollArea
        layout="fill"
        visibility="subtle"
        topShadow
        viewportRef={listRef}
        viewportClassName={[
          'explorer-tree-scroll',
          hasAnySelection ? 'is-selecting' : '',
          menu ? 'has-menu' : '',
        ]
          .filter(Boolean)
          .join(' ')}
        viewportProps={{
          role: isSearchMode ? 'listbox' : 'tree',
          'aria-multiselectable': 'true',
          'aria-label': t('workbench:explorer.treeAria'),
          'aria-activedescendant': activeDescendantId,
          tabIndex: 0,
          onFocus: handleTreeFocus,
          onKeyDown: handleTreeKeyDown,
        }}
      >
        {isSearchMode ? (
          isSearchStale || (searchLoading && searchItems.length === 0) ? (
            <div className="side-empty side-loading">
              <span className="spinner sm" />
              {t('workbench:explorer.searching')}
            </div>
          ) : searchError ? (
            <div className="side-empty error-text">{searchError}</div>
          ) : visibleRows.length === 0 ? (
            <div className="side-empty">{t('workbench:explorer.noSearchResults')}</div>
          ) : (
            <>
              {visibleRows.map((row, idx) => renderRow(row, idx))}
              {searchTruncated && (
                <div className="explorer-truncated-note">
                  {t('workbench:explorer.searchTruncated', { count: visibleRows.length })}
                </div>
              )}
            </>
          )
        ) : rootLoading && !rootNodes ? (
          <div className="side-empty side-loading">
            <span className="spinner sm" />
            {t('workbench:explorer.loadingFiles')}
          </div>
        ) : rootError ? (
          <div className="side-empty error-text">{rootError}</div>
        ) : !rootNodes ? (
          workspaceId ? (
            <div className="side-empty side-loading">
              <span className="spinner sm" />
              {t('workbench:explorer.loadingFiles')}
            </div>
          ) : (
            <div className="side-empty">{t('workbench:explorer.emptyDir')}</div>
          )
        ) : rootNodes.length === 0 ? (
          <div className="side-empty">{t('workbench:explorer.emptyDir')}</div>
        ) : (
          visibleRows.map((row, idx) => renderRow(row, idx))
        )}
      </ScrollArea>

      {hasAnySelection ? (
        <div
          className="explorer-selection-bar"
          role="region"
          aria-label={t('workbench:explorer.selectionBarAria')}
        >
          <div className="explorer-selection-meta">
            <span className="explorer-selection-count tabular">
              {t('workbench:explorer.selectedCount', { count: selectedStats.total })}
            </span>
            <span className="explorer-selection-detail">
              {selectedStats.dirs > 0 && selectedStats.files > 0
                ? t('workbench:explorer.selectedDirsAndFiles', {
                    dirs: selectedStats.dirs,
                    files: selectedStats.files,
                  })
                : selectedStats.dirs > 0
                  ? t('workbench:explorer.selectedDirsOnly', { count: selectedStats.dirs })
                  : t('workbench:explorer.selectedFilesOnly', { count: selectedStats.files })}
            </span>
          </div>
          <div className="explorer-selection-acts">
            <button
              type="button"
              className="btn primary small"
              onClick={() => {
                if (onAddScopeTargets(selectedAllTargets) !== false) clearSelection();
              }}
            >
              <Plus size={12} />
              {t('workbench:explorer.addToReview')}
            </button>
            {reviewRepos.length > 0 && (
              <button
                type="button"
                className="btn small"
                title={t('workbench:explorer.replaceScopeTitle')}
                onClick={() => {
                  if (onAddScopeTargets(selectedAllTargets, { replace: true }) !== false) {
                    clearSelection();
                  }
                }}
              >
                <Replace size={11} />
                {t('workbench:explorer.replaceScope')}
              </button>
            )}
            {anySelectedInScope && (
              <button
                type="button"
                className="btn small ghost"
                title={t('workbench:explorer.removeSelectedTitle')}
                onClick={() => {
                  onRemoveScopeTargets(selectedAllTargets);
                  clearSelection();
                }}
              >
                <Minus size={11} />
              </button>
            )}
            <button
              type="button"
              className="icon-btn xs"
              title={t('workbench:changes.cancelMultiSelect')}
              aria-label={t('workbench:changes.cancelMultiSelect')}
              onClick={clearSelection}
            >
              <X size={12} />
            </button>
          </div>
        </div>
      ) : (
        reviewRepos.length > 0 && (
          <button
            type="button"
            className="explorer-scope-banner"
            onClick={onOpenScopeReady}
            title={t('workbench:explorer.viewCurrentScopeTitle')}
          >
            <ShieldCheck size={13} />
            <span className="explorer-scope-banner-text">{scopeBannerSummary}</span>
            <span className="spacer" />
            <span className="explorer-scope-banner-cta">{t('workbench:explorer.viewScope')}</span>
          </button>
        )
      )}

      {menuPresence.mounted &&
        lastMenu &&
        (() => {
          const active = menu ?? lastMenu;
          const isBatch = selectedKeys.has(active.row.node.pathKey) && selectedEntries.length > 1;
          const actionTargets = isBatch ? selectedAllTargets : active.row.targets;
          const actionCount = isBatch ? selectedEntries.length : 1;
          const canReview = actionTargets.length > 0;
          const canRemove = isBatch ? anySelectedInScope : active.row.coverage === 'exact';
          const canReplace = canReview && reviewRepos.length > 0;
          const pos = positionContextMenu(active.x, active.y, 226, 224);
          return createPortal(
            <div
              ref={menuRef}
              className="context-menu js-motion"
              role="menu"
              inert={!menu}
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
              {canReview && (
                <button
                  role="menuitem"
                  onClick={() => {
                    setMenu(null);
                    if (onAddScopeTargets(actionTargets) !== false && isBatch) clearSelection();
                  }}
                >
                  <Plus size={13} />
                  {isBatch
                    ? t('workbench:explorer.addSelectedToScope', { count: actionCount })
                    : t('workbench:changes.addToReviewScope')}
                </button>
              )}
              {canReplace && (
                <button
                  role="menuitem"
                  onClick={() => {
                    setMenu(null);
                    if (onAddScopeTargets(actionTargets, { replace: true }) !== false && isBatch) {
                      clearSelection();
                    }
                  }}
                >
                  <Replace size={13} />
                  {isBatch
                    ? t('workbench:explorer.replaceScopeWithSelected', { count: actionCount })
                    : t('workbench:explorer.replaceScopeWithItem')}
                </button>
              )}
              {canRemove && (
                <button
                  role="menuitem"
                  onClick={() => {
                    setMenu(null);
                    onRemoveScopeTargets(actionTargets);
                    if (isBatch) clearSelection();
                  }}
                >
                  <Minus size={13} />
                  {isBatch
                    ? t('workbench:explorer.removeSelectedFromScope', { count: actionCount })
                    : t('workbench:changes.removeFromReviewScope')}
                </button>
              )}
              {canReview && <div className="context-menu-sep" />}
              {!isBatch && !active.row.node.directory && (
                <button
                  role="menuitem"
                  onClick={() => {
                    setMenu(null);
                    previewFile(active.row);
                  }}
                >
                  <Eye size={13} />
                  {t('workbench:explorer.previewReadonly')}
                </button>
              )}
              {!isBatch && active.row.node.directory && !active.row.node.symlink && !isSearchMode && (
                <button
                  role="menuitem"
                  onClick={() => {
                    setMenu(null);
                    toggleDirectory(active.row.node);
                  }}
                >
                  <ChevronRight size={13} />
                  {expandedKeys.has(active.row.node.pathKey)
                    ? t('workbench:explorer.collapseFolder')
                    : t('workbench:explorer.expandFolder')}
                </button>
              )}
              <button
                role="menuitem"
                onClick={() => {
                  const text = isBatch
                    ? selectedEntries.map((entry) => entry.normPath).join('\n')
                    : active.row.normPath;
                  setMenu(null);
                  const store = useApp.getState();
                  void call(window.collate.app.copy({ text }))
                    .then(() => store.notify('success', t('workbench:changes.copiedFilePath')))
                    .catch(store.setError);
                }}
              >
                <Copy size={13} />
                {isBatch
                  ? t('workbench:explorer.copySelectedPaths', { count: actionCount })
                  : t('workbench:changes.copyFilePath')}
              </button>
              {hasAnySelection && (
                <>
                  <div className="context-menu-sep" />
                  <button
                    role="menuitem"
                    onClick={() => {
                      setMenu(null);
                      clearSelection();
                    }}
                  >
                    <X size={13} />
                    {t('workbench:changes.cancelMultiSelect')}
                  </button>
                </>
              )}
            </div>,
            document.body,
          );
        })()}
    </div>
  );

  function renderRow(row: ExplorerRow, index: number) {
    const { node, normPath, depth, repoRoot, repoBranch, reviewable, coverage, gitDeco } = row;
    const expanded = node.directory && !node.symlink && expandedKeys.has(node.pathKey);
    const loading = node.directory && loadingKeys.has(node.pathKey);
    const dirError = node.directory ? dirErrors[node.pathKey] : undefined;
    const children = node.directory ? childrenByKey[node.pathKey] : undefined;
    const isEmptyExpandedDir =
      !isSearchMode && expanded && !loading && !dirError && Array.isArray(children) && children.length === 0;
    const isMulti = selectedKeys.has(node.pathKey);
    const isPreviewing = !node.directory && activePreviewKey === node.pathKey;
    const isFocused = focusedKey === node.pathKey;
    const { base, dir } = splitDisplayPath(normPath);

    const checkState: 'selected' | 'exact' | 'ancestor' | 'partial' | 'none' = isMulti
      ? 'selected'
      : coverage;

    const disabledReason = node.ignored
      ? t('workbench:explorer.ignoredNotReviewable')
      : node.symlink
        ? t('workbench:explorer.symlinkNotReviewable')
        : t('workbench:explorer.outsideRepoNotReviewable');

    return (
      <div key={node.pathKey} className="explorer-node-wrap">
        <div
          id={`${treeId}-row-${index}`}
          className={[
            'explorer-row',
            isPreviewing ? 'selected' : '',
            isMulti ? 'multi-selected' : '',
            isFocused ? 'focused' : '',
            coverage === 'exact' ? 'in-scope' : '',
            coverage === 'ancestor' ? 'ancestor-scope' : '',
            node.ignored ? 'is-ignored' : '',
            gitDeco ? `git-${gitDeco}` : '',
          ]
            .filter(Boolean)
            .join(' ')}
          data-explorer-key={node.pathKey}
          role={isSearchMode ? 'option' : 'treeitem'}
          aria-expanded={node.directory && !isSearchMode ? expanded : undefined}
          aria-selected={isMulti || isPreviewing}
          style={{ paddingLeft: isSearchMode ? 6 : 6 + depth * 14 }}
          onMouseDown={(event) => {
            ctrlMouseDownRef.current = null;
            if (
              (event.target as HTMLElement | null)?.closest(
                '.explorer-check, .explorer-chev, .explorer-row-acts',
              )
            ) {
              return;
            }
            if (event.button === 0 && shouldSuppressPreviewOnClick(event)) {
              event.preventDefault();
              if (platform === 'darwin' && event.ctrlKey && !event.metaKey) {
                ctrlMouseDownRef.current = {
                  key: node.pathKey,
                  handledContextMenu: false,
                  handledClick: false,
                };
                applyRowMultiSelect(row, { shift: event.shiftKey, toggle: true }, true);
              }
            }
          }}
          onContextMenu={(event) => {
            event.preventDefault();
            if (
              platform === 'darwin' &&
              ctrlMouseDownRef.current?.key === node.pathKey &&
              !ctrlMouseDownRef.current.handledContextMenu
            ) {
              ctrlMouseDownRef.current.handledContextMenu = true;
              return;
            }
            setFocusedKey(node.pathKey);
            setMenu({ row, x: event.clientX, y: event.clientY });
          }}
        >
          {!isSearchMode && depth > 0 && (
            <span className="explorer-guides" aria-hidden="true">
              {Array.from({ length: depth }, (_, level) => (
                <span key={level} className="explorer-guide" style={{ left: 12 + level * 14 }} />
              ))}
            </span>
          )}

          {!isSearchMode && (
            <button
              type="button"
              tabIndex={-1}
              className={`explorer-chev ${node.directory && !node.symlink ? '' : 'is-leaf'}`}
              disabled={!node.directory || node.symlink}
              aria-hidden={!node.directory || node.symlink}
              onClick={(e) => {
                e.stopPropagation();
                toggleDirectory(node);
              }}
            >
              {loading ? (
                <span className="spinner xs" />
              ) : node.directory && !node.symlink ? (
                <ChevronRight size={12} className={`chev-rot ${expanded ? 'open' : ''}`} />
              ) : null}
            </button>
          )}

          {reviewable ? (
            <button
              type="button"
              tabIndex={-1}
              className={`explorer-check state-${checkState}`}
              title={
                isMulti
                  ? t('workbench:explorer.unselectItem')
                  : coverage === 'ancestor'
                    ? t('workbench:explorer.coveredByParentTooltip')
                    : t('workbench:explorer.selectForReview')
              }
              aria-label={t('workbench:explorer.selectItemAria', { path: normPath })}
              aria-pressed={isMulti}
              onMouseDown={(e) => {
                e.stopPropagation();
                ctrlMouseDownRef.current = null;
                if (e.button === 0 && (e.shiftKey || (platform === 'darwin' && e.ctrlKey && !e.metaKey))) {
                  e.preventDefault();
                }
                if (e.button === 0 && platform === 'darwin' && e.ctrlKey && !e.metaKey) {
                  ctrlMouseDownRef.current = {
                    key: node.pathKey,
                    handledContextMenu: false,
                    handledClick: false,
                  };
                  applyRowMultiSelect(row, { shift: e.shiftKey, toggle: true });
                }
              }}
              onClick={(e) => {
                e.stopPropagation();
                if (
                  platform === 'darwin' &&
                  ctrlMouseDownRef.current?.key === node.pathKey &&
                  !ctrlMouseDownRef.current.handledClick
                ) {
                  ctrlMouseDownRef.current.handledClick = true;
                  return;
                }
                applyRowMultiSelect(row, { shift: e.shiftKey, toggle: true });
              }}
            >
              {(checkState === 'selected' || checkState === 'exact' || checkState === 'ancestor') && (
                <Check size={9} strokeWidth={2.8} />
              )}
              {checkState === 'partial' && <i className="explorer-check-dot" />}
            </button>
          ) : (
            <span className="explorer-check-spacer" title={disabledReason} aria-hidden="true" />
          )}

          <button
            type="button"
            tabIndex={-1}
            className="explorer-open"
            title={reviewable ? normPath : `${normPath} · ${disabledReason}`}
            onClick={(event: ReactMouseEvent<HTMLButtonElement>) => {
              if (
                platform === 'darwin' &&
                ctrlMouseDownRef.current?.key === node.pathKey &&
                !ctrlMouseDownRef.current.handledClick
              ) {
                ctrlMouseDownRef.current.handledClick = true;
                return;
              }
              if (shouldSuppressPreviewOnClick(event)) {
                event.preventDefault();
                applyRowMultiSelect(
                  row,
                  { shift: event.shiftKey, toggle: event.metaKey || event.ctrlKey },
                  true,
                );
                return;
              }
              setFocusedKey(node.pathKey);
              if (node.directory) {
                if (!isSearchMode) {
                  toggleDirectory(node);
                } else if (reviewable) {
                  applyRowMultiSelect(row, { shift: false, toggle: true });
                }
              } else {
                previewFile(row);
              }
            }}
          >
            <NodeIcon node={node} expanded={expanded} isRepoRoot={Boolean(repoRoot)} />
            <span className="explorer-label">
              <span className="explorer-name">{isSearchMode ? base : node.name}</span>
              {isSearchMode && dir && <span className="explorer-parent-dir">{dir}</span>}
              {!isSearchMode && repoBranch && (
                <span className="explorer-repo-branch" title={repoBranch}>
                  {repoBranch}
                </span>
              )}
            </span>
          </button>

          {gitDeco &&
            (node.directory ? (
              <span className={`explorer-dir-dot ${gitDeco}`} aria-hidden="true" />
            ) : (
              <span className={`explorer-git-badge ${gitDeco}`} aria-hidden="true">
                {gitDecoGlyph(gitDeco)}
              </span>
            ))}

          {reviewable && (
            <div className="explorer-row-acts">
              {coverage === 'ancestor' ? (
                <span
                  className="explorer-scope-tag ancestor"
                  title={t('workbench:explorer.coveredByParentTooltip')}
                >
                  <Check size={11} />
                </span>
              ) : (
                <button
                  type="button"
                  tabIndex={-1}
                  className={`icon-btn xs explorer-scope-btn ${coverage === 'exact' ? 'in-scope' : ''}`}
                  title={
                    isMulti && selectedEntries.length > 1
                      ? t('workbench:explorer.addSelectedToScope', { count: selectedEntries.length })
                      : coverage === 'exact'
                        ? t('workbench:changes.removeFromReviewScope')
                        : t('workbench:changes.addToReviewScope')
                  }
                  aria-label={
                    coverage === 'exact'
                      ? t('workbench:explorer.removeItemAria', { path: normPath })
                      : t('workbench:explorer.addItemAria', { path: normPath })
                  }
                  onClick={(e) => {
                    e.stopPropagation();
                    if (isMulti && selectedEntries.length > 1) {
                      if (onAddScopeTargets(selectedAllTargets) !== false) clearSelection();
                    } else if (coverage === 'exact') {
                      onRemoveScopeTargets(row.targets);
                    } else {
                      onAddScopeTargets(row.targets);
                    }
                  }}
                >
                  {isMulti && selectedEntries.length > 1 ? (
                    <Plus size={12} />
                  ) : coverage === 'exact' ? (
                    <Minus size={12} />
                  ) : (
                    <Plus size={12} />
                  )}
                </button>
              )}
            </div>
          )}
        </div>

        {!isSearchMode && expanded && dirError && (
          <div className="explorer-inline-state error-text" style={{ paddingLeft: 26 + (depth + 1) * 14 }}>
            <span>{dirError}</span>
          </div>
        )}
        {isEmptyExpandedDir && (
          <div className="explorer-inline-state" style={{ paddingLeft: 26 + (depth + 1) * 14 }}>
            <span>{t('workbench:explorer.emptyDir')}</span>
          </div>
        )}
      </div>
    );
  }
}
