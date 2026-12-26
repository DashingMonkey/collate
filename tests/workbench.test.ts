import { describe, expect, it } from 'vitest';
import { createCollateI18n } from '../shared/i18n';
import type {
  ChangeEntry,
  GitOperation,
  HistoryCommit,
  Profile,
  Report,
  RepositoryStatus,
  Snapshot,
  Task,
} from '../shared/types';
import {
  ACCENT_THEMES,
  COMPOSER_DEFAULT_HEIGHT,
  COMPOSER_MIN_HEIGHT,
  HISTORY_AUTO_LOAD_LIMIT,
  MAX_MULTI_REVIEW_MODELS,
  MAX_SCOPE_PATHS_PER_REPO,
  POLL_BASE_MS,
  POLL_MAX_MS,
  POLL_REVIEW_MS,
  activeSessionFailure,
  activeWorkspaceReviewTasks,
  addScopeTargets,
  applyMultiSelect,
  batchIncompleteTasks,
  batchReusableSnapshotIds,
  buildChangeGroups,
  buildExplorerGitDecorations,
  buildPushFailContext,
  clampCommitPopoverTop,
  clampComposerHeight,
  clampDiffDrawerRatio,
  clearCommittedDrafts,
  consumeSettledSessionTasks,
  countSelectedDirectoryFiles,
  createSessionBatchTracker,
  decodeModelChoice,
  directoryCoverage,
  encodeModelChoice,
  findHistorySashTarget,
  findRepoAtWorkspaceDir,
  findScopeOverflowRepo,
  formatDuration,
  formatScopeChipLabels,
  fullPath,
  hasActiveReviewTask,
  isCodebaseReport,
  isCommitReport,
  isCommittedOperation,
  isDirectoryScopePath,
  isPartiallyStaged,
  isPushFailedOperation,
  isStaged,
  isUntracked,
  isWorktreeChanged,
  mergeTaskPreservingBatchMeta,
  needsProfileSettings,
  nextPollDelayMs,
  nextSessionFailures,
  parseRefs,
  partitionWorkspaces,
  positionContextMenu,
  pruneDeletedBatchReports,
  pushFailDetailText,
  registerBatchResume,
  registerBatchRetry,
  removeScopeTargets,
  replaceScopeTargets,
  reportDurationMs,
  reportFileStats,
  reportFileTarget,
  reportMatchesIndex,
  reportReadFiles,
  reportSeverityCounts,
  reportSkillName,
  reportSubagentCount,
  reportTargetSummary,
  reportThinkingMode,
  reportTitle,
  resetDiscardPaths,
  resizeAdjacentPaneWeights,
  resolveAccent,
  resolveActiveReportId,
  resolveAnchoredLineRange,
  resolveBatchToolbarTabs,
  resolveBatchVisibleTasks,
  resolveCompletionSwitch,
  resolveComposerMaxHeight,
  resolveHistoryExpandedRepos,
  resolveShiftAnchor,
  resolveSidebarStatusSummary,
  resolveTheme,
  resolveWorkspaceNodeTargets,
  sanitizeSelectedModels,
  scopeCoverageForTargets,
  settleSessionBatchTask,
  shouldAutoLoadHistoryPage,
  shouldCloseAnchoredPopoverOnScroll,
  shouldSuppressPreviewOnClick,
  showTitlebarBrand,
  showToolbarReviewButton,
  snapshotFileGlyph,
  splitDisplayPath,
  stepComposerHeight,
  stepDiffDrawerRatio,
  syncBatchTrackerTasks,
  toggleDirectoryPrefix,
  toggleSelectedModel,
  touchReportKeepAlive,
  workspaceStatusSignature,
} from '../src/workbench';
import { thinkingModeLabelKey } from '../shared/models';
import {
  DIAGRAM_MAX_SOURCE_LENGTH,
  DIAGRAM_MAX_ZOOM,
  DIAGRAM_MIN_ZOOM,
  centeredCamera,
  clampDiagramZoom,
  computeFitScale,
  computeInlineHeight,
  computeViewBox,
  formatViewBox,
  panCameraBy,
  parseSvgViewBox,
  prepareStreamingMarkdown,
  prepareVectorSvgMarkup,
  repairMermaidSyntax,
  sanitizeMermaidSource,
  zoomCameraAt,
} from '../src/diagram';
import {
  PROVIDER_PRESETS,
  buildPresetConfig,
  deriveProviderInputBytes,
  formatContextTokens,
  lookupModelSpec,
  modelContextTokens,
  previewChatEndpoint,
  profileModels,
  recommendedBudgetForModel,
  resolveEffectiveModelConfig,
  sanitizeModelSettings,
} from '../shared/models';
import { graphRows } from '../src/graph';

const change: ChangeEntry = {
  pathKey: 'opaque-path',
  displayPath: 'src/service.ts',
  oldPathKey: null,
  oldDisplayPath: null,
  indexStatus: 'M',
  worktreeStatus: '.',
  conflict: false,
  headMode: '100644',
  indexMode: '100644',
};
const snapshot: Snapshot = {
  id: 'snapshot',
  repoId: 'repo',
  repositoryDisplayName: 'api',
  headOid: 'head',
  indexTreeOid: 'tree',
  branchRef: 'refs/heads/main',
  objectFormat: 'sha1',
  capturedAt: '',
  targetKind: 'staged',
  commitOid: null,
  commitSubject: null,
  baseRef: null,
  mergeBaseOid: null,
  files: [{ pathKey: change.pathKey, displayPath: change.displayPath } as Snapshot['files'][number]],
  completeness: 'complete',
  limitations: [],
};
const report: Report = {
  id: 'report',
  reviewId: 'review',
  workspaceId: 'workspace',
  createdAt: '',
  rawMarkdown: '# Freeform report',
  metadata: {},
  snapshots: [snapshot],
  coverage: { complete: true, provided: [], omitted: [], limitations: [] },
};
const status: RepositoryStatus = {
  repoId: 'repo',
  revision: 1,
  coreSessionId: 'session',
  branchName: 'main',
  upstream: null,
  indexConflict: false,
  entries: [change],
  expected: { headOid: 'head', indexTreeOid: 'tree', branchRef: 'refs/heads/main', fingerprint: 'first' },
};

describe('review belongs to an exact staged snapshot', () => {
  it('ignores working-tree edits and fingerprint changes while the staged tree is unchanged', () => {
    expect(
      reportMatchesIndex(report, [
        {
          ...status,
          entries: [{ ...change, worktreeStatus: 'M' }],
          expected: { ...status.expected, fingerprint: 'changed-worktree' },
        },
      ]),
    ).toBe(true);
  });
  it('invalidates on staging, commit, branch change, conflicts or another staged repository', () => {
    for (const expected of [
      { ...status.expected, indexTreeOid: 'new-tree' },
      { ...status.expected, headOid: 'new-head' },
      { ...status.expected, branchRef: 'refs/heads/other' },
    ])
      expect(reportMatchesIndex(report, [{ ...status, expected }])).toBe(false);
    expect(reportMatchesIndex(report, [{ ...status, indexConflict: true }])).toBe(false);
    expect(reportMatchesIndex(report, [status, { ...status, repoId: 'another' }])).toBe(false);
    expect(reportMatchesIndex(report, [{ ...status, entries: [] }])).toBe(false);
  });
});
describe('report references resolve only to captured file identities', () => {
  it('uses an immutable snapshot even when a file has a line reference', () => {
    expect(reportFileTarget(report, './api/src/service.ts#L12-L14')).toMatchObject({
      kind: 'snapshot',
      snapshotId: 'snapshot',
      pathKey: 'opaque-path',
      position: 'drawer',
    });
    expect(reportFileTarget(report, 'src/service.ts:12')?.kind).toBe('snapshot');
  });
  it('refuses unknown paths and ambiguous filenames across repositories', () => {
    expect(reportFileTarget(report, '../../secrets')).toBeUndefined();
    expect(reportFileTarget(report, 'https://example.test/src/service.ts')).toBeUndefined();
    const multi = {
      ...report,
      snapshots: [snapshot, { ...snapshot, id: 'other', repositoryDisplayName: 'web' }],
    };
    expect(reportFileTarget(multi, 'src/service.ts')).toBeUndefined();
    expect(reportFileTarget(multi, 'web/src/service.ts')?.kind).toBe('snapshot');
  });
  it('resolves encoded Markdown links without losing literal percent filenames', () => {
    for (const displayPath of ['src/中文.ts', 'src/my file.ts', 'src/100%.ts']) {
      const captured = {
        ...report,
        snapshots: [{ ...snapshot, files: [{ ...snapshot.files[0], displayPath }] }],
      };
      expect(reportFileTarget(captured, `${encodeURI(displayPath)}#L12`)).toMatchObject({
        pathKey: change.pathKey,
      });
      expect(reportFileTarget(captured, displayPath)).toMatchObject({ pathKey: change.pathKey });
    }
  });
});
describe('fullPath renders platform-native separators', () => {
  it('keeps Windows backslashes and strips the long-path prefix', () => {
    expect(fullPath('D:\\MySpace\\gitee', 'win32')).toBe('D:\\MySpace\\gitee');
    expect(fullPath('\\\\?\\D:\\MySpace\\gitee', 'win32')).toBe('D:\\MySpace\\gitee');
    expect(fullPath('\\\\?\\UNC\\server\\share\\proj', 'win32')).toBe('\\\\server\\share\\proj');
    expect(fullPath('\\\\?\\Volume{1234}\\repo', 'win32')).toBe('\\\\?\\Volume{1234}\\repo');
    expect(fullPath('D:/MySpace/gitee', 'win32')).toBe('D:\\MySpace\\gitee');
  });
  it('keeps macOS forward slashes', () => {
    expect(fullPath('/Users/dev/gitee', 'darwin')).toBe('/Users/dev/gitee');
    expect(fullPath('/Users/dev/gitee', 'win32')).toBe('\\Users\\dev\\gitee');
  });
  it('returns empty for a missing path', () => {
    expect(fullPath(undefined, 'win32')).toBe('');
    expect(fullPath(null, 'darwin')).toBe('');
  });
});

describe('change entry classification handles partial staging (MM)', () => {
  const entry = (indexStatus: string, worktreeStatus: string): ChangeEntry => ({
    ...change,
    indexStatus,
    worktreeStatus,
  });

  it('keeps partially staged MM files visible in both staged and worktree groups', () => {
    const mm = entry('M', 'M');
    expect(isStaged(mm)).toBe(true);
    expect(isWorktreeChanged(mm)).toBe(true);
    expect(isPartiallyStaged(mm)).toBe(true);
    expect(isUntracked(mm)).toBe(false);
  });

  it('separates staged-only, worktree-only, untracked and ignored entries cleanly', () => {
    const stagedOnly = entry('A', '.');
    expect(isStaged(stagedOnly)).toBe(true);
    expect(isWorktreeChanged(stagedOnly)).toBe(false);
    expect(isPartiallyStaged(stagedOnly)).toBe(false);

    const worktreeOnly = entry('.', 'M');
    expect(isStaged(worktreeOnly)).toBe(false);
    expect(isWorktreeChanged(worktreeOnly)).toBe(true);
    expect(isPartiallyStaged(worktreeOnly)).toBe(false);

    const untracked = entry('?', '?');
    expect(isStaged(untracked)).toBe(false);
    expect(isWorktreeChanged(untracked)).toBe(false);
    expect(isUntracked(untracked)).toBe(true);

    const ignored = entry('!', '!');
    expect(isStaged(ignored)).toBe(false);
    expect(isWorktreeChanged(ignored)).toBe(false);
    expect(isUntracked(ignored)).toBe(false);
  });

  it('keeps staged, worktree and untracked sections visible even when empty unless filtering by query', () => {
    expect(buildChangeGroups(undefined, '')).toEqual([]);

    const emptyRepo = buildChangeGroups([], '');
    expect(emptyRepo.map((g) => [g.id, g.label, g.matchedFiles.length])).toEqual([
      ['index', '暂存的更改', 0],
      ['worktree', '更改', 0],
      ['untracked', '未跟踪', 0],
    ]);

    const onlyStaged = buildChangeGroups([entry('M', '.')], '');
    expect(onlyStaged.map((g) => [g.id, g.matchedFiles.length])).toEqual([
      ['index', 1],
      ['worktree', 0],
      ['untracked', 0],
    ]);

    const searched = buildChangeGroups([entry('M', '.')], 'service');
    expect(searched.map((g) => [g.id, g.matchedFiles.length])).toEqual([['index', 1]]);
    expect(buildChangeGroups([entry('M', '.')], 'not-found')).toEqual([]);
  });
});

describe('hard reset preview lists only tracked changes', () => {
  const entry = (indexStatus: string, worktreeStatus: string, displayPath: string): ChangeEntry => ({
    ...change,
    indexStatus,
    worktreeStatus,
    displayPath,
  });

  it('keeps staged, unstaged and conflicted files but drops untracked ones', () => {
    expect(
      resetDiscardPaths([
        entry('M', '.', 'staged.ts'),
        entry('.', 'M', 'unstaged.ts'),
        entry('M', 'M', 'partial.ts'),
        entry('?', '?', 'new-file.ts'),
      ]),
    ).toEqual(['staged.ts', 'unstaged.ts', 'partial.ts']);
  });

  it('returns nothing for a clean worktree', () => {
    expect(resetDiscardPaths([])).toEqual([]);
  });
});

describe('graphRows tracks incoming lines and merge lanes cleanly', () => {
  it('omits incoming segment for top HEAD commit and connects merge parents', () => {
    const commits: HistoryCommit[] = [
      { oid: 'c3', parents: ['c2', 'b1'], subject: 'merge', author: 'a', time: '', refs: 'HEAD -> main' },
      { oid: 'c2', parents: ['c1'], subject: 'main work', author: 'a', time: '', refs: '' },
      { oid: 'b1', parents: ['c1'], subject: 'branch work', author: 'a', time: '', refs: '' },
      { oid: 'c1', parents: [], subject: 'init', author: 'a', time: '', refs: '' },
    ];
    const rows = graphRows(commits);
    expect(rows[0].incoming).toBe(false);
    expect(rows[0].lane).toBe(0);
    expect(rows[0].parents).toEqual([0, 1]);
    expect(rows[1].incoming).toBe(true);
    expect(rows[1].through).toEqual([{ from: 1, to: 1 }]);
    expect(rows[2].lane).toBe(1);
    expect(rows[2].parents).toEqual([0]);
    expect(rows[3].parents).toEqual([]);
  });
});

describe('parseRefs and report titles distinguish commit reviews and local slash branches', () => {
  it('classifies --decorate=full local slash branches, remotes and tags accurately', () => {
    const parsed = parseRefs(
      'HEAD -> refs/heads/feat/login, refs/heads/release/v1, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1.2.0',
    );
    expect(parsed.current).toBe('feat/login');
    expect(parsed.branches).toEqual(['release/v1']);
    expect(parsed.remotes).toEqual(['origin/main']);
    expect(parsed.tags).toEqual(['v1.2.0']);
  });

  it('derives unified report titles and target summaries for staged, commit and multi-repo reviews', () => {
    expect(isCommitReport(report)).toBe(false);
    expect(reportTitle(report)).toBe('暂存代码审查报告');
    expect(reportTargetSummary(report)).toBe('api');

    const singleCommit = {
      metadata: {
        reviewTarget: {
          kind: 'commit',
          items: [
            {
              repoId: 'r1',
              repoName: 'order-api',
              commitOid: '24e6a126d0c4f5bd7c9dee1e10e2cb41248ed087',
              commitSubject: 'feat: filter',
              fileCount: 2,
            },
          ],
        },
      },
    };
    expect(isCommitReport(singleCommit)).toBe(true);
    expect(reportTitle(singleCommit)).toBe('历史提交审查报告');
    expect(reportTargetSummary(singleCommit)).toBe('order-api@24e6a126');

    const multiCommit = {
      metadata: {
        reviewTarget: {
          kind: 'commit',
          items: [
            {
              repoId: 'r1',
              repoName: 'order-api',
              commitOid: 'a'.repeat(40),
              commitSubject: '',
              fileCount: 1,
            },
            {
              repoId: 'r2',
              repoName: 'web-client',
              commitOid: 'b'.repeat(40),
              commitSubject: '',
              fileCount: 1,
            },
          ],
        },
      },
    };
    expect(reportTitle(multiCommit)).toBe('历史提交审查报告');
    expect(reportTargetSummary(multiCommit)).toBe('order-api@aaaaaaaa、web-client@bbbbbbbb');
  });
});

describe('multi-select range and toggle helper', () => {
  const ordered = ['a', 'b', 'c', 'd', 'e'];

  it('handles plain click, toggle add/remove, and shift ranges in both directions', () => {
    const first = applyMultiSelect(ordered, new Set(), null, 'b', { shift: false, toggle: false });
    expect([...first.selected]).toEqual(['b']);
    expect(first.anchor).toBe('b');

    const ranged = applyMultiSelect(ordered, first.selected, first.anchor, 'd', {
      shift: true,
      toggle: false,
    });
    expect([...ranged.selected]).toEqual(['b', 'c', 'd']);
    expect(ranged.anchor).toBe('b');

    const reversed = applyMultiSelect(ordered, ranged.selected, ranged.anchor, 'a', {
      shift: true,
      toggle: false,
    });
    expect([...reversed.selected]).toEqual(['a', 'b']);
    expect(reversed.anchor).toBe('b');

    const toggledOn = applyMultiSelect(ordered, reversed.selected, reversed.anchor, 'e', {
      shift: false,
      toggle: true,
    });
    expect([...toggledOn.selected]).toEqual(['a', 'b', 'e']);
    expect(toggledOn.anchor).toBe('e');

    const toggledOff = applyMultiSelect(ordered, toggledOn.selected, toggledOn.anchor, 'b', {
      shift: false,
      toggle: true,
    });
    expect([...toggledOff.selected]).toEqual(['a', 'e']);
  });

  it('suppresses diff preview on Shift/Ctrl/Meta clicks and falls back to active row for Shift anchor', () => {
    expect(shouldSuppressPreviewOnClick({ shiftKey: false, ctrlKey: false, metaKey: false })).toBe(false);
    expect(shouldSuppressPreviewOnClick({ shiftKey: true, ctrlKey: false, metaKey: false })).toBe(true);
    expect(shouldSuppressPreviewOnClick({ shiftKey: false, ctrlKey: true, metaKey: false })).toBe(true);
    expect(shouldSuppressPreviewOnClick({ shiftKey: false, ctrlKey: false, metaKey: true })).toBe(true);

    expect(resolveShiftAnchor(ordered, 'b', 'd')).toBe('b');
    expect(resolveShiftAnchor(ordered, 'missing', 'd')).toBe('d');
    expect(resolveShiftAnchor(ordered, null, 'c')).toBe('c');
    expect(resolveShiftAnchor(ordered, null, 'missing')).toBeNull();
  });
});

describe('push failure modal context and detail formatting', () => {
  const baseOp: GitOperation = {
    id: 'op-1',
    repoId: 'repo-1',
    kind: 'commit',
    state: 'committed_push_failed',
    actualCommitOid: 'a'.repeat(40),
    actualTreeOid: 'b'.repeat(40),
    actualMessage: 'feat: test push fail',
    remoteName: 'origin',
    targetRef: 'refs/heads/main',
    error: {
      code: 'NON_FAST_FORWARD',
      message: '! [rejected] main -> main (non-fast-forward)',
      retry: 'after-user-action',
    },
    updatedAt: '2026-11-28T00:00:00Z',
  };

  it('identifies committed push failures and builds reset-ready modal context', () => {
    expect(isPushFailedOperation(baseOp)).toBe(true);
    expect(isPushFailedOperation({ ...baseOp, state: 'push_outcome_unknown' })).toBe(true);
    expect(isPushFailedOperation({ ...baseOp, state: 'completed', error: null })).toBe(false);
    expect(isPushFailedOperation({ ...baseOp, state: 'rejected_before_commit' })).toBe(false);

    const ctx = buildPushFailContext({
      repoId: 'repo-1',
      repoName: 'order-api',
      branchName: 'main',
      operation: baseOp,
      redoMessage: 'feat: test push fail',
      fromCommit: true,
      aheadCount: 1,
    });
    expect(ctx.commitOid).toBe('a'.repeat(40));
    expect(ctx.redoMessage).toBe('feat: test push fail');
    expect(ctx.noUpstream).toBe(false);
    expect(ctx.upstreamCommand).toBeNull();
    expect(pushFailDetailText(ctx)).toBe('! [rejected] main -> main (non-fast-forward)');
  });

  it('derives upstream setup command when pushing a branch without upstream', () => {
    const noUpOp: GitOperation = {
      ...baseOp,
      kind: 'push',
      state: 'failed',
      actualCommitOid: null,
      error: {
        code: 'UPSTREAM_REQUIRED',
        message: '没有明确 upstream，请先在外部 Git 工具配置',
        retry: 'after-user-action',
      },
    };
    const ctx = buildPushFailContext({
      repoId: 'repo-1',
      repoName: 'order-api',
      branchName: 'feat/reset-modal',
      operation: { ...noUpOp, actualCommitOid: 'c'.repeat(40) },
      headOid: 'c'.repeat(40),
      fromCommit: false,
    });
    expect(ctx.noUpstream).toBe(true);
    expect(ctx.upstreamCommand).toBe('git push -u origin feat/reset-modal');
    // 纯推送失败绝不能提供撤销无关历史提交的 commitOid。
    expect(ctx.commitOid).toBeNull();
    expect(pushFailDetailText(ctx)).toContain('git push -u origin feat/reset-modal');
  });
});

describe('model presets and automatic context budgets', () => {
  it('recognizes 1M-context models like deepseek-flash and defaults generous budgets', () => {
    const spec = lookupModelSpec('deepseek-flash');
    expect(spec?.contextTokens).toBe(1_000_000);
    expect(recommendedBudgetForModel('deepseek-flash').maxInputBytes).toBe(4_000_000);
    expect(recommendedBudgetForModel('deepseek/deepseek-v4.1-flash-1017').maxInputBytes).toBe(4_000_000);
    expect(recommendedBudgetForModel('custom-unknown-model').maxInputBytes).toBe(2_000_000);

    const dsPreset = PROVIDER_PRESETS.find((p) => p.id === 'deepseek')!;
    const cfg = buildPresetConfig(dsPreset);
    expect(cfg.model).toBe('deepseek-flash');
    expect(cfg.models).toEqual(['deepseek-flash', 'deepseek-v4-pro']);
    expect(cfg.maxInputBytes).toBe(4_000_000);
    expect(previewChatEndpoint('https://api.deepseek.com/')).toBe(
      'https://api.deepseek.com/chat/completions',
    );
    expect(profileModels({ model: 'm1', models: ['m2', 'm1'] })).toEqual(['m2', 'm1']);
    expect(profileModels({ model: 'm0', models: ['m2'] })).toEqual(['m0', 'm2']);
    expect(decodeModelChoice(encodeModelChoice('pid', 'deepseek-flash'))).toEqual({
      profileId: 'pid',
      model: 'deepseek-flash',
    });
  });

  it('drops retired or stale default models while preserving spec lookup across families', () => {
    const allPresetModelIds = PROVIDER_PRESETS.flatMap((p) => p.models.map((m) => m.id));
    for (const removed of [
      'deepseek-chat',
      'deepseek-reasoner',
      'gpt-5',
      'gpt-4.1',
      'o4-mini',
      'qwen3-coder-plus',
      'qwq-plus',
      'doubao-seed-1-6-thinking',
      'deepseek-r1',
      'deepseek/deepseek-flash',
    ]) {
      expect(allPresetModelIds).not.toContain(removed);
    }

    // 聚合与本机服务默认不预填易过时或未下载的模型，引导使用「获取模型列表」
    for (const emptyPresetId of ['openrouter', 'siliconflow', 'ollama', 'lmstudio', 'compatible']) {
      const preset = PROVIDER_PRESETS.find((p) => p.id === emptyPresetId)!;
      expect(preset.models).toEqual([]);
      const cfg = buildPresetConfig(preset);
      expect(cfg.model).toBe('');
      expect(cfg.models).toEqual([]);
    }

    // 新一代主力预设均能正确默认 4M 预算并启用思考标记
    for (const id of [
      'gpt-6.2-sol',
      'gemini-4-neon',
      'gemini-4-carbon',
      'gemini-4-hydrogen',
      'qwen4-max',
      'doubao-seed-evolving',
      'glm-5.4',
    ]) {
      const rec = recommendedBudgetForModel(id);
      expect(rec.maxInputBytes).toBe(4_000_000);
      expect(rec.supportsThinking).toBe(true);
    }

    const geminiPreset = PROVIDER_PRESETS.find((p) => p.id === 'gemini')!;
    expect(geminiPreset).toBeDefined();
    expect(geminiPreset.provider).toBe('compatible');
    expect(geminiPreset.defaultEnvVar).toBe('GEMINI_API_KEY');
    const geminiCfg = buildPresetConfig(geminiPreset);
    expect(geminiCfg.baseUrl).toBe('https://generativelanguage.googleapis.com/v1beta/openai');
    expect(geminiCfg.model).toBe('gemini-4-neon');
    expect(geminiCfg.maxInputBytes).toBe(4_000_000);
    expect(previewChatEndpoint(geminiCfg.baseUrl)).toBe(
      'https://generativelanguage.googleapis.com/v1beta/openai/chat/completions',
    );
    expect(lookupModelSpec('models/gemini-4-neon')?.contextTokens).toBe(1_000_000);

    // 远端拉取或旧配置里带前缀/标签的模型仍可识别规格
    expect(lookupModelSpec('anthropic/claude-sonnet-5.5')?.supportsThinking).toBe(true);
    expect(lookupModelSpec('google/gemini-4-neon:free')?.contextTokens).toBe(1_000_000);
    expect(lookupModelSpec('qwen3-coder:30b')?.contextTokens).toBe(256_000);
    expect(lookupModelSpec('deepseek-r1:32b')?.supportsThinking).toBe(true);
    expect(lookupModelSpec('glm-4.7-flash')?.supportsThinking).toBe(false);
  });

  it('resolves per-model overrides cleanly without cross-model pollution', () => {
    const baseCfg = {
      model: 'google/gemini-4-neon',
      models: [
        'google/gemini-4-neon',
        'deepseek/deepseek-chat',
        'meta-llama/llama-3.3-70b-instruct',
        'custom-local',
      ],
      maxOutputTokens: 32_768,
      maxInputBytes: 200_000,
      maxToolCalls: 48,
      thinking: 'default' as const,
      modelSettings: {
        'meta-llama/llama-3.3-70b-instruct': {
          contextTokens: 65_536,
          contextSource: 'remote' as const,
          toolsEnabled: false,
        },
        'custom-local': {
          contextTokens: 32_768,
          contextSource: 'custom' as const,
          maxOutputTokens: 16_384,
          thinking: 'enabled' as const,
        },
      },
    };

    // 1. 内置 128K/8K 模型不受同服务商 32K 输出模型污染
    const ds = resolveEffectiveModelConfig(baseCfg, 'deepseek/deepseek-chat');
    expect(ds.contextTokens).toBe(128_000);
    expect(ds.contextSource).toBe('builtin');
    expect(ds.maxOutputTokens).toBe(8_192);
    expect(ds.outputSource).toBe('builtin');
    expect(ds.toolsEnabled).toBe(true);
    expect(ds.hasCustomOverride).toBe(false);

    // 2. 远端持久化上下文 + 模型级禁用工具
    const llama = resolveEffectiveModelConfig(baseCfg, 'meta-llama/llama-3.3-70b-instruct');
    expect(llama.contextTokens).toBe(65_536);
    expect(llama.contextSource).toBe('remote');
    expect(llama.toolsEnabled).toBe(false);
    expect(llama.hasCustomOverride).toBe(true);
    expect(modelContextTokens(baseCfg, 'meta-llama/llama-3.3-70b-instruct')).toBe(65_536);

    // 3. 纯远端上下文未改其他项时不算自定义覆盖
    const remoteOnly = resolveEffectiveModelConfig(
      {
        ...baseCfg,
        modelSettings: {
          'meta-llama/llama-3.3-70b-instruct': {
            contextTokens: 65_536,
            contextSource: 'remote',
          },
        },
      },
      'meta-llama/llama-3.3-70b-instruct',
    );
    expect(remoteOnly.contextSource).toBe('remote');
    expect(remoteOnly.hasCustomOverride).toBe(false);

    // 4. 用户自定义模型覆盖
    const custom = resolveEffectiveModelConfig(baseCfg, 'custom-local');
    expect(custom.contextTokens).toBe(32_768);
    expect(custom.contextSource).toBe('custom');
    expect(custom.maxOutputTokens).toBe(16_384);
    expect(custom.thinking).toBe('enabled');
    expect(custom.hasCustomOverride).toBe(true);

    // 5. sanitizeModelSettings 剔除已移除模型与空对象，并保留思考强度档位（含 xhigh / max）
    const sanitized = sanitizeModelSettings(
      {
        'custom-local': { contextTokens: 32_768, contextSource: 'custom', thinking: 'xhigh' },
        'removed-model': { contextTokens: 64_000 },
        'deepseek/deepseek-chat': {},
      },
      baseCfg.models,
    );
    expect(sanitized).toEqual({
      'custom-local': { contextTokens: 32_768, contextSource: 'custom', thinking: 'xhigh' },
    });
    expect(
      resolveEffectiveModelConfig(
        {
          ...baseCfg,
          modelSettings: { 'custom-local': { thinking: 'max' } },
        },
        'custom-local',
      ).thinking,
    ).toBe('max');

    // 5b. maxConcurrency 继承、0（禁用子代理）覆盖、边界钳制与清理保留
    const inheritedConc = resolveEffectiveModelConfig({ ...baseCfg, maxConcurrency: 2 }, 'custom-local');
    expect(inheritedConc.maxConcurrency).toBe(2);
    expect(inheritedConc.concurrencyOverridden).toBe(false);

    const zeroOverride = resolveEffectiveModelConfig(
      {
        ...baseCfg,
        maxConcurrency: 4,
        modelSettings: { 'custom-local': { maxConcurrency: 0 } },
      },
      'custom-local',
    );
    expect(zeroOverride.maxConcurrency).toBe(0);
    expect(zeroOverride.concurrencyOverridden).toBe(true);
    expect(zeroOverride.hasCustomOverride).toBe(true);

    const sanitizedConc = sanitizeModelSettings(
      {
        'custom-local': { maxConcurrency: 0 },
        'deepseek/deepseek-chat': { maxConcurrency: 12 },
      },
      baseCfg.models,
    );
    expect(sanitizedConc).toEqual({
      'custom-local': { maxConcurrency: 0 },
      'deepseek/deepseek-chat': { maxConcurrency: 8 },
    });

    // 5c. 已知上下文下输出上限 >= 上下文时，前端与后端同步自适应钳制，未知上下文不误钳制
    const clampedPreset = resolveEffectiveModelConfig(
      {
        ...baseCfg,
        modelSettings: {
          'custom-local': { contextTokens: 128_000, contextSource: 'custom', maxOutputTokens: 131_072 },
        },
      },
      'custom-local',
    );
    expect(clampedPreset.maxOutputTokens).toBe(64_000);
    expect(clampedPreset.outputClamped).toBe(true);

    const clampedSmallLocal = resolveEffectiveModelConfig(
      {
        ...baseCfg,
        maxOutputTokens: 16_384,
        modelSettings: {
          'custom-local': { contextTokens: 8_192, contextSource: 'custom' },
        },
      },
      'custom-local',
    );
    expect(clampedSmallLocal.maxOutputTokens).toBe(4_096);
    expect(clampedSmallLocal.outputClamped).toBe(true);

    const unclampedFallbackCtx = resolveEffectiveModelConfig(
      {
        ...baseCfg,
        modelSettings: {
          'custom-local': { maxOutputTokens: 131_072 },
        },
      },
      'custom-local',
    );
    expect(unclampedFallbackCtx.contextSource).toBe('fallback');
    expect(unclampedFallbackCtx.maxOutputTokens).toBe(131_072);
    expect(unclampedFallbackCtx.outputClamped).toBe(false);

    // 6. 自动升级旧版低字节护栏并正确格式化十进制与二进制 K 档位
    expect(deriveProviderInputBytes(baseCfg)).toBe(4_000_000);
    expect(
      deriveProviderInputBytes({
        model: 'deepseek/deepseek-chat',
        models: ['deepseek/deepseek-chat'],
        maxInputBytes: 200_000,
      }),
    ).toBe(2_000_000);
    expect(formatContextTokens(256)).toBe('256');
    expect(formatContextTokens(4_096)).toBe('4K');
    expect(formatContextTokens(8_192)).toBe('8K');
    expect(formatContextTokens(16_384)).toBe('16K');
    expect(formatContextTokens(32_768)).toBe('32K');
    expect(formatContextTokens(65_536)).toBe('64K');
    expect(formatContextTokens(128_000)).toBe('128K');
    expect(formatContextTokens(131_072)).toBe('128K');
    expect(formatContextTokens(256_000)).toBe('256K');
    expect(formatContextTokens(262_144)).toBe('256K');
    expect(formatContextTokens(512_000)).toBe('512K');
    expect(formatContextTokens(1_000_000)).toBe('1M');
  });
});

describe('color theme and accent resolution default to light and copper while preserving saved values', () => {
  it('defaults theme to light and preserves explicit dark or light', () => {
    expect(resolveTheme(undefined)).toBe('light');
    expect(resolveTheme(null)).toBe('light');
    expect(resolveTheme('unknown')).toBe('light');
    expect(resolveTheme('light')).toBe('light');
    expect(resolveTheme('dark')).toBe('dark');
  });

  it('resolves supported accents and falls back safely for unknown values', () => {
    expect(ACCENT_THEMES.map((item) => item.id)).toEqual([
      'copper',
      'cyan',
      'cobalt',
      'macaron',
      'pixel-lemon',
    ]);
    expect(resolveAccent(undefined)).toBe('copper');
    expect(resolveAccent('copper')).toBe('copper');
    expect(resolveAccent('cyan')).toBe('cyan');
    expect(resolveAccent('cobalt')).toBe('cobalt');
    expect(resolveAccent('macaron')).toBe('macaron');
    expect(resolveAccent('pixel-lemon')).toBe('pixel-lemon');
    expect(resolveAccent('unknown')).toBe('copper');
  });
});

describe('titlebar brand visibility adapts to platform window chrome', () => {
  it('hides the titlebar brand beside macOS traffic lights and keeps it on Windows/Linux', () => {
    expect(showTitlebarBrand('darwin')).toBe(false);
    expect(showTitlebarBrand('win32')).toBe(true);
    expect(showTitlebarBrand('linux')).toBe(true);
  });
});

describe('positionContextMenu anchors menus to cursor and flips near viewport edges', () => {
  it('opens down-right by default and flips upward or leftward when space runs out', () => {
    expect(positionContextMenu(120, 140, 200, 150, 1280, 800)).toEqual({
      left: 120,
      top: 140,
      origin: 'top left',
      flippedY: false,
    });
    expect(positionContextMenu(120, 740, 200, 150, 1280, 800)).toEqual({
      left: 120,
      top: 590,
      origin: 'bottom left',
      flippedY: true,
    });
    expect(positionContextMenu(1220, 740, 200, 150, 1280, 800)).toEqual({
      left: 1020,
      top: 590,
      origin: 'bottom right',
      flippedY: true,
    });
  });
});

describe('session review failure state stays scoped to the current session', () => {
  const failedTask: Task = {
    taskId: 'task-1',
    workspaceId: 'ws-a',
    state: 'failed',
    error: {
      code: 'AUTH_REQUIRED',
      message: '模型服务鉴权失败（HTTP 401），请检查模型设置中的 API Key 与服务地址；未自动重试',
      retry: 'after-user-action',
    },
  };

  it('ignores empty or report-backed workspaces and surfaces only current-session failures', () => {
    expect(activeSessionFailure(null, false)).toBeNull();
    expect(activeSessionFailure(undefined, false)).toBeNull();
    expect(activeSessionFailure(failedTask, false)).toBe(failedTask);
    expect(activeSessionFailure(failedTask, true)).toBeNull();
    expect(activeSessionFailure({ ...failedTask, state: 'cancelled' }, false)).toBeNull();
    const resumableStop: Task = { ...failedTask, state: 'cancelled', error: null, resumable: true };
    expect(activeSessionFailure(resumableStop, false)).toBe(resumableStop);
    expect(activeSessionFailure(resumableStop, true)).toBeNull();
    expect(nextSessionFailures({}, 'ws-a', resumableStop)['ws-a']).toBe(resumableStop);
  });

  it('tracks failures per workspace and clears them when a new review starts or finishes', () => {
    const withFailure = nextSessionFailures({}, 'ws-a', failedTask);
    expect(withFailure['ws-a']).toBe(failedTask);

    const withOther = nextSessionFailures(withFailure, 'ws-b', {
      ...failedTask,
      taskId: 'task-2',
      workspaceId: 'ws-b',
    });
    expect(Object.keys(withOther)).toEqual(['ws-a', 'ws-b']);

    const afterRetry = nextSessionFailures(withOther, 'ws-a', {
      taskId: 'task-3',
      workspaceId: 'ws-a',
      state: 'capturing',
    });
    expect(afterRetry['ws-a']).toBeUndefined();
    expect(afterRetry['ws-b']?.taskId).toBe('task-2');

    expect(
      nextSessionFailures(afterRetry, 'ws-a', { taskId: 'task-3', workspaceId: 'ws-a', state: 'running' }),
    ).toBe(afterRetry);
  });

  it('identifies auth and profile configuration errors that should link to model settings', () => {
    expect(needsProfileSettings(failedTask.error)).toBe(true);
    expect(
      needsProfileSettings({ code: 'EXECUTOR_NOT_CONFIGURED', message: '请先配置模型服务', retry: 'never' }),
    ).toBe(true);
    expect(needsProfileSettings({ code: 'POLICY_REQUIRED', message: '请保存配置', retry: 'never' })).toBe(
      true,
    );
    expect(
      needsProfileSettings({ code: 'NETWORK_ERROR', message: '网络超时', retry: 'after-user-action' }),
    ).toBe(false);
    expect(needsProfileSettings(null)).toBe(false);
  });
});

describe('CJK typography and tag vertical centering CSS contracts', () => {
  it('places CJK system UI fonts before Latin-only fonts and avoids forcing monospace on Chinese tags', async () => {
    const fs = await import('node:fs/promises');
    const styles = await fs.readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
    const workbench = await fs.readFile(new URL('../src/workbench.css', import.meta.url), 'utf8');

    const sansBlock = styles.match(/--font-sans:\s*([^;]+);/)?.[1] ?? '';
    expect(sansBlock.indexOf('PingFang SC')).toBeGreaterThan(-1);
    expect(sansBlock.indexOf('Microsoft YaHei UI')).toBeGreaterThan(-1);
    expect(sansBlock.indexOf('PingFang SC')).toBeLessThan(sansBlock.indexOf('-apple-system'));

    const pillBlock = styles.match(/\.pill\s*\{([^}]+)\}/)?.[1] ?? '';
    expect(pillBlock).toContain('display: inline-flex');
    expect(pillBlock).toContain('align-items: center');
    expect(pillBlock).toContain('justify-content: center');

    const diffCountBlock = workbench.match(/\.preview-header\s+\.diff-count\s*\{([^}]+)\}/)?.[1] ?? '';
    expect(diffCountBlock).not.toContain('var(--mono)');
    expect(diffCountBlock).toContain('tabular-nums');

    const filePartialBlock = workbench.match(/\.file-partial\s*\{([^}]+)\}/)?.[1] ?? '';
    expect(filePartialBlock).toContain('display: inline-flex');
    expect(filePartialBlock).not.toContain('var(--mono)');
  });
});

describe('workbench chrome layout and statusbar contracts', () => {
  it('keeps cross-column headers aligned at 44px, controls at --ctrl-h-sm, and removes panel-footer across stylesheets and App', async () => {
    const fs = await import('node:fs/promises');
    const styles = await fs.readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
    const workbench = await fs.readFile(new URL('../src/workbench.css', import.meta.url), 'utf8');
    const pixel = await fs.readFile(new URL('../src/themes/pixel-lemon.css', import.meta.url), 'utf8');
    const app = await fs.readFile(new URL('../src/App.tsx', import.meta.url), 'utf8');

    const getBlocks = (css: string, selectorPattern: string) =>
      [...css.matchAll(new RegExp(`^${selectorPattern}\\s*\\{([^}]+)\\}`, 'gm'))].map((m) => m[1]);

    const panelHeadingBlocks = getBlocks(workbench, '\\.panel-heading');
    const reviewToolbarBlocks = getBlocks(workbench, '\\.review-toolbar');
    const previewHeaderBlocks = getBlocks(workbench, '\\.preview-header');
    expect(panelHeadingBlocks).toHaveLength(1);
    expect(reviewToolbarBlocks).toHaveLength(1);
    expect(previewHeaderBlocks).toHaveLength(1);
    expect(panelHeadingBlocks[0]).toMatch(/(?:^|[;\s])height:\s*44px\b/);
    expect(reviewToolbarBlocks[0]).toMatch(/(?:^|[;\s])height:\s*44px\b/);
    expect(previewHeaderBlocks[0]).toMatch(/(?:^|[;\s])height:\s*44px\b/);
    expect(pixel).not.toMatch(/\.(?:panel-heading|review-toolbar|preview-header)\s*\{[^}]*\bheight\s*:/);

    const railBlocks = getBlocks(workbench, '\\.rail');
    expect(railBlocks).toHaveLength(1);
    expect(railBlocks[0]).toMatch(/(?:^|[;\s])padding:\s*5px 0 8px\b/);

    const previewBtnBlocks = getBlocks(
      workbench,
      '\\.preview-header\\s+\\.diff-tools\\s+button,\\s+\\.preview-header\\s*>\\s*button',
    );
    expect(previewBtnBlocks).toHaveLength(1);
    expect(previewBtnBlocks[0]).toMatch(/(?:^|[;\s])width:\s*28px\b/);
    expect(previewBtnBlocks[0]).toMatch(/(?:^|[;\s])height:\s*28px\b/);
    expect(previewBtnBlocks[0]).toMatch(/(?:^|[;\s])flex:\s*none\b/);

    const ghostSelectBlocks = getBlocks(styles, '\\.xselect\\.ghost\\s+\\.xselect-btn');
    const scopeSelectBlocks = getBlocks(styles, '\\.xselect\\.scope\\s+\\.xselect-btn');
    const themePillBlocks = getBlocks(styles, '\\.theme-pill');
    const reviewBtnBlocks = getBlocks(workbench, '\\.review-button');
    expect(ghostSelectBlocks).toHaveLength(1);
    expect(scopeSelectBlocks).toHaveLength(1);
    expect(themePillBlocks).toHaveLength(1);
    expect(reviewBtnBlocks).toHaveLength(1);
    expect(ghostSelectBlocks[0]).toMatch(/(?:^|[;\s])height:\s*var\(--ctrl-h-sm\)/);
    expect(scopeSelectBlocks[0]).toMatch(/(?:^|[;\s])height:\s*var\(--ctrl-h-sm\)/);
    expect(themePillBlocks[0]).toMatch(/(?:^|[;\s])height:\s*var\(--ctrl-h-sm\)/);
    expect(reviewBtnBlocks[0]).toMatch(/(?:^|[;\s])height:\s*var\(--ctrl-h-sm\)/);

    expect(workbench).not.toMatch(/\.panel-footer\b/);
    expect(pixel).not.toMatch(/\.panel-footer\b/);
    expect(app).not.toMatch(/className=["'][^"']*panel-footer/);
    expect(workbench).not.toMatch(/\.btn\.allcode\b/);
    expect(getBlocks(workbench, '\\.sb-summary')).toHaveLength(1);
  });

  it('derives sidebar statusbar summaries consistently across workspace, collapse, and git states', () => {
    const base = {
      activeWorkspaceId: 'ws-1',
      collapsed: false,
      hasGitRepos: true,
      stagedCount: 3,
      unstagedCount: 5,
      repoCount: 2,
      reportCount: 12,
    };

    expect(resolveSidebarStatusSummary({ ...base, activeWorkspaceId: '', sidebar: 'commit' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, collapsed: true, sidebar: 'files' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, collapsed: true, sidebar: 'commit' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, collapsed: true, sidebar: 'history' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, collapsed: true, sidebar: 'reports' })).toBeNull();

    expect(resolveSidebarStatusSummary({ ...base, sidebar: 'files' })).toEqual({ kind: 'files' });
    expect(resolveSidebarStatusSummary({ ...base, sidebar: 'commit' })).toEqual({
      kind: 'commit',
      staged: 3,
      unstaged: 5,
    });
    expect(resolveSidebarStatusSummary({ ...base, sidebar: 'history' })).toEqual({
      kind: 'history',
      repoCount: 2,
    });
    expect(resolveSidebarStatusSummary({ ...base, sidebar: 'reports' })).toEqual({
      kind: 'reports',
      reportCount: 12,
    });

    // Non-Git folder workspace omits duplicate commit/history summaries already shown on .sb-btn
    expect(resolveSidebarStatusSummary({ ...base, hasGitRepos: false, sidebar: 'commit' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, hasGitRepos: false, sidebar: 'history' })).toBeNull();
    expect(resolveSidebarStatusSummary({ ...base, hasGitRepos: false, sidebar: 'files' })).toEqual({
      kind: 'files',
    });
    expect(resolveSidebarStatusSummary({ ...base, hasGitRepos: false, sidebar: 'reports' })).toEqual({
      kind: 'reports',
      reportCount: 12,
    });
  });
});

describe('commit draft clearing after commit and commit+push', () => {
  it('clears drafts only for operations that actually created a local commit', () => {
    expect(isCommittedOperation({ state: 'completed' })).toBe(true);
    expect(isCommittedOperation({ state: 'committed' })).toBe(true);
    expect(isCommittedOperation({ state: 'committed_push_failed' })).toBe(true);
    expect(isCommittedOperation({ state: 'push_outcome_unknown' })).toBe(true);
    expect(isCommittedOperation({ state: 'rejected_before_commit' })).toBe(false);
    expect(isCommittedOperation({ state: 'commit_failed' })).toBe(false);
    expect(isCommittedOperation({ state: 'commit_outcome_unknown' })).toBe(false);
    expect(isCommittedOperation({ state: 'committed_unverified' })).toBe(false);
    expect(isCommittedOperation({ state: 'failed' })).toBe(false);

    const drafts = {
      repoA: { text: 'feat: first', version: 1, edit: 3, candidate: 'suggested' },
      repoB: { text: 'fix: push failed', version: 2, edit: 4 },
      repoC: { text: 'chore: rejected', version: 1, edit: 2 },
      repoD: { text: 'feat: newly typed', version: 1, edit: 6 },
    };
    const submittedEdits = new Map([
      ['repoA', 3],
      ['repoB', 4],
      ['repoC', 2],
      ['repoD', 5],
    ]);
    const cleared = clearCommittedDrafts(
      drafts,
      [
        { repoId: 'repoA', state: 'completed' },
        { repoId: 'repoB', state: 'committed_push_failed' },
        { repoId: 'repoC', state: 'rejected_before_commit' },
        { repoId: 'repoD', state: 'completed' },
      ],
      submittedEdits,
    );
    expect(cleared.repoA).toEqual({ text: '', version: 1, edit: 4, candidate: undefined });
    expect(cleared.repoB).toEqual({ text: '', version: 2, edit: 5, candidate: undefined });
    expect(cleared.repoC).toEqual(drafts.repoC);
    // 提交期间用户已重新输入新内容时，不覆盖用户输入。
    expect(cleared.repoD).toEqual(drafts.repoD);
  });
});

describe('toolbar review button deduplicates ready-view and report-view actions', () => {
  it('shows the top-right stop button only during live running views and hides it on ready/report screens', () => {
    expect(
      showToolbarReviewButton({
        running: false,
        hasReport: false,
        commitReadyVisible: false,
      }),
    ).toBe(false);
    expect(
      showToolbarReviewButton({
        running: false,
        hasReport: true,
        commitReadyVisible: true,
      }),
    ).toBe(false);
    expect(
      showToolbarReviewButton({
        running: true,
        hasReport: false,
        commitReadyVisible: false,
      }),
    ).toBe(true);
    expect(
      showToolbarReviewButton({
        running: true,
        hasReport: false,
        commitReadyVisible: true,
      }),
    ).toBe(true);
    expect(
      showToolbarReviewButton({
        running: true,
        hasReport: true,
        commitReadyVisible: false,
      }),
    ).toBe(false);
    expect(
      showToolbarReviewButton({
        running: false,
        hasReport: true,
        commitReadyVisible: false,
      }),
    ).toBe(false);
    expect(
      showToolbarReviewButton({
        running: false,
        hasReport: true,
        commitReadyVisible: false,
        repoReadyVisible: true,
      }),
    ).toBe(false);
  });
});

describe('codebase review directory filtering and report file links', () => {
  it('toggles non-overlapping directory prefixes and computes selected file counts', () => {
    let dirs = toggleDirectoryPrefix([], 'src/components');
    expect(dirs).toEqual(['src/components']);
    dirs = toggleDirectoryPrefix(dirs, 'core/src');
    expect(dirs).toEqual(['core/src', 'src/components']);
    // 选中上级目录 src 时自动收敛掉已选子目录 src/components。
    dirs = toggleDirectoryPrefix(dirs, 'src');
    expect(dirs).toEqual(['core/src', 'src']);
    expect(directoryCoverage(dirs, 'src')).toBe('exact');
    expect(directoryCoverage(dirs, 'src/components')).toBe('ancestor');
    expect(directoryCoverage(dirs, 'docs')).toBe('none');
    // 已被上级目录覆盖的子目录点击不会重复加入。
    expect(toggleDirectoryPrefix(dirs, 'src/components')).toEqual(['core/src', 'src']);
    // 再次点击已选目录可取消。
    expect(toggleDirectoryPrefix(dirs, 'src')).toEqual(['core/src']);

    const tree = {
      totalFiles: 30,
      directories: [
        { path: 'core', fileCount: 12 },
        { path: 'core/src', fileCount: 10 },
        { path: 'src', fileCount: 15 },
        { path: 'src/components', fileCount: 7 },
      ],
    };
    expect(countSelectedDirectoryFiles(tree, [])).toBe(30);
    expect(countSelectedDirectoryFiles(tree, ['core/src', 'src'])).toBe(25);
  });

  it('resolves codebase report titles, read files and line-anchored preview targets safely', () => {
    const codebaseReport: Report = {
      id: 'rep-codebase',
      reviewId: 'rev-1',
      workspaceId: 'ws-1',
      createdAt: '',
      rawMarkdown: '# 仓库代码审查',
      snapshots: [],
      coverage: { complete: false, provided: [], omitted: [], limitations: [] },
      metadata: {
        readFiles: [{ repoId: 'r1', repoName: 'order-api', path: 'src/service.ts' }],
        reviewTarget: {
          kind: 'codebase',
          items: [
            {
              repoId: 'r1',
              repoName: 'order-api',
              commitOid: null,
              commitSubject: null,
              fileCount: 10,
              source: 'working',
              paths: ['src'],
            },
            {
              repoId: 'r2',
              repoName: 'web-client',
              commitOid: null,
              commitSubject: null,
              fileCount: 8,
              source: 'working',
              paths: [],
            },
          ],
        },
      },
    };
    expect(isCodebaseReport(codebaseReport)).toBe(true);
    expect(isCommitReport(codebaseReport)).toBe(false);
    expect(reportTitle(codebaseReport)).toBe('仓库代码审查报告');
    expect(reportTargetSummary(codebaseReport)).toBe('order-api (1 目录)、web-client');
    // 仓库代码审查报告 coverage.provided 为空，列表摘要统计不得退化为 0 个文件。
    expect(reportFileStats(codebaseReport)).toEqual({ kind: 'codebase', read: 1, total: 18 });
    expect(reportReadFiles(codebaseReport)).toEqual([
      { repoId: 'r1', repoName: 'order-api', path: 'src/service.ts' },
    ]);

    expect(reportFileTarget(codebaseReport, 'order-api/src/service.ts#L18')).toEqual({
      kind: 'reportFile',
      reportId: 'rep-codebase',
      repoId: 'r1',
      path: 'src/service.ts',
      line: 18,
      title: 'order-api/src/service.ts',
      position: 'drawer',
      origin: 'right',
    });
    // 多仓库下不带仓库前缀的裸路径拒绝猜测，路径穿越与外链拒绝解析。
    expect(reportFileTarget(codebaseReport, 'src/service.ts')).toBeUndefined();
    expect(reportFileTarget(codebaseReport, 'order-api/../secret')).toBeUndefined();
    expect(reportFileTarget(codebaseReport, 'https://example.test/order-api/src/service.ts')).toBeUndefined();

    // 单仓库下支持不带仓库前缀的相对路径。
    const singleRepo: Report = {
      ...codebaseReport,
      metadata: {
        reviewTarget: {
          kind: 'codebase',
          items: [
            {
              repoId: 'r1',
              repoName: 'order-api',
              commitOid: null,
              commitSubject: null,
              fileCount: 10,
              source: 'head',
            },
          ],
        },
      },
    };
    expect(reportTitle(singleRepo)).toBe('仓库代码审查报告');
    expect(reportTargetSummary(singleRepo)).toBe('order-api');
    expect(reportDurationMs({ metadata: { durationMs: 12_500 } })).toBe(12_500);
    expect(
      reportDurationMs({
        metadata: { orchestration: { mode: 'multi', durationMs: 42_000, specialistCount: 3 } },
      }),
    ).toBe(42_000);
    expect(reportDurationMs({ metadata: {} })).toBeNull();
    expect(reportSkillName({ metadata: { skillName: '安全专项审查' } })).toBe('安全专项审查');
    expect(reportSkillName({ metadata: { skillId: 'builtin:dependency-security' } })).toBe(
      '依赖安全审查（内置）',
    );
    expect(reportSkillName({ metadata: {} })).toBe('默认审查（内置）');
    expect(
      reportSubagentCount({
        metadata: { orchestration: { mode: 'multi', specialistCount: 4 } },
      }),
    ).toBe(4);
    expect(reportSubagentCount({ metadata: {} })).toBe(0);
    expect(reportFileTarget(singleRepo, 'src/service.ts:42')).toEqual({
      kind: 'reportFile',
      reportId: 'rep-codebase',
      repoId: 'r1',
      path: 'src/service.ts',
      line: 42,
      title: 'src/service.ts',
      position: 'drawer',
      origin: 'right',
    });
  });
});

describe('session report opening ignores historical reports on startup and avoids polling races', () => {
  it('resolves only explicitly selected reports for the active workspace', () => {
    expect(resolveActiveReportId(null, 'ws-a')).toBeNull();
    expect(resolveActiveReportId({ workspaceId: 'ws-a', reportId: 'rep-1' }, '')).toBeNull();
    expect(resolveActiveReportId({ workspaceId: 'ws-b', reportId: 'rep-1' }, 'ws-a')).toBeNull();
    expect(resolveActiveReportId({ workspaceId: 'ws-a', reportId: 'rep-1' }, 'ws-a')).toBe('rep-1');
  });

  it('consumes only session-started review tasks once and drops failed/cancelled tasks', () => {
    const historicalCompleted: Task = {
      taskId: 'hist-1',
      workspaceId: 'ws-a',
      state: 'completed',
      reportId: 'rep-old',
    };
    const runningTask: Task = {
      taskId: 'sess-1',
      workspaceId: 'ws-a',
      state: 'running',
    };
    const finishedTask: Task = {
      taskId: 'sess-1',
      workspaceId: 'ws-a',
      state: 'completed',
      reportId: 'rep-new',
    };
    const cancelledTask: Task = {
      taskId: 'sess-2',
      workspaceId: 'ws-a',
      state: 'cancelled',
    };

    // 历史已完成任务不在 pending 集合中，不会被自动打开。
    const coldStart = consumeSettledSessionTasks(new Set(), [historicalCompleted]);
    expect(coldStart.settled).toEqual([]);
    expect(coldStart.nextPending.size).toBe(0);

    // 本会话发起的任务运行中时保持等待。
    const whileRunning = consumeSettledSessionTasks(new Set(['sess-1', 'sess-2']), [
      runningTask,
      historicalCompleted,
    ]);
    expect(whileRunning.settled).toEqual([]);
    expect([...whileRunning.nextPending]).toEqual(['sess-1', 'sess-2']);

    // 本会话发起的任务完成或取消时均被消费并移出 pending，后续轮询不会再次触发。
    const onComplete = consumeSettledSessionTasks(whileRunning.nextPending, [
      finishedTask,
      cancelledTask,
      historicalCompleted,
    ]);
    expect(onComplete.settled.map((t) => [t.taskId, t.state, t.reportId])).toEqual([
      ['sess-1', 'completed', 'rep-new'],
      ['sess-2', 'cancelled', undefined],
    ]);
    expect(onComplete.nextPending.size).toBe(0);

    const nextPoll = consumeSettledSessionTasks(onComplete.nextPending, [finishedTask, historicalCompleted]);
    expect(nextPoll.settled).toEqual([]);

    // 兜底兼容：若仅 reviewId 命中待观察集合也能正常消费。
    const viaReviewId = consumeSettledSessionTasks(new Set(['rev-alias']), [
      {
        taskId: 'task-external',
        reviewId: 'rev-alias',
        workspaceId: 'ws-a',
        state: 'completed',
        reportId: 'rep-alias',
      },
    ]);
    expect(viaReviewId.settled.map((t) => t.reportId)).toEqual(['rep-alias']);
    expect(viaReviewId.nextPending.size).toBe(0);
  });
});

describe('global button hover styles avoid unintended nested hover rectangles', () => {
  it('removes global bare button hover background and keeps nested report button transparent', async () => {
    const fs = await import('node:fs/promises');
    const styles = await fs.readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
    const workbench = await fs.readFile(new URL('../src/workbench.css', import.meta.url), 'utf8');

    expect(styles).not.toMatch(/(^|\n)button:hover:not\(:disabled\)\s*\{/);
    const reportOpenHover = workbench.match(/\.report-history-open:hover[^{]*\{([^}]+)\}/)?.[1] ?? '';
    expect(reportOpenHover).toContain('background: transparent');
  });
});

describe('Mermaid diagram vector viewport math', () => {
  it('parses viewBox or width/height fallback and prepares vector SVG markup', () => {
    expect(parseSvgViewBox('<svg viewBox="-8 -4 640 320" width="100%"></svg>')).toEqual({
      x: -8,
      y: -4,
      w: 640,
      h: 320,
    });
    expect(parseSvgViewBox('<svg width="400px" height="200px"></svg>')).toEqual({
      x: 0,
      y: 0,
      w: 400,
      h: 200,
    });
    expect(parseSvgViewBox('<div>not svg</div>')).toBeNull();

    const prepared = prepareVectorSvgMarkup(
      '<svg id="d1" width="100%" style="max-width: 640px;" viewBox="0 0 640 320"><g /></svg>',
    );
    expect(prepared).toContain('width="100%"');
    expect(prepared).toContain('height="100%"');
    expect(prepared).toContain('preserveAspectRatio="xMidYMid meet"');
    expect(prepared).not.toContain('max-width');
  });

  it('keeps pointer world coordinate stationary when zooming around an off-center cursor', () => {
    const box = { x: 0, y: 0, w: 800, h: 400 };
    const viewport = { w: 800, h: 400 };
    const fitScale = computeFitScale(box, viewport, 0, 2);
    expect(fitScale).toBe(1);

    const initial = centeredCamera(box);
    const offsetX = 120;
    const offsetY = -60;
    const worldBeforeX = initial.cx + offsetX / (fitScale * initial.zoom);
    const worldBeforeY = initial.cy + offsetY / (fitScale * initial.zoom);

    const zoomed = zoomCameraAt(initial, 2.5, offsetX, offsetY, fitScale);
    const worldAfterX = zoomed.cx + offsetX / (fitScale * zoomed.zoom);
    const worldAfterY = zoomed.cy + offsetY / (fitScale * zoomed.zoom);
    expect(worldAfterX).toBeCloseTo(worldBeforeX, 6);
    expect(worldAfterY).toBeCloseTo(worldBeforeY, 6);

    const panned = panCameraBy(zoomed, 50, -25, fitScale);
    expect(panned.cx).toBeCloseTo(zoomed.cx - 50 / (fitScale * zoomed.zoom), 6);
    expect(panned.cy).toBeCloseTo(zoomed.cy + 25 / (fitScale * zoomed.zoom), 6);

    const vb = computeViewBox(viewport, fitScale, initial);
    expect(formatViewBox(vb)).toBe('0 0 800 400');
  });

  it('clamps zoom bounds and inline diagram height safely', () => {
    expect(clampDiagramZoom(0.01)).toBe(DIAGRAM_MIN_ZOOM);
    expect(clampDiagramZoom(99)).toBe(DIAGRAM_MAX_ZOOM);
    expect(clampDiagramZoom(Number.NaN)).toBe(1);

    expect(computeInlineHeight({ x: 0, y: 0, w: 300, h: 60 }, 720)).toBe(180);
    expect(computeInlineHeight({ x: 0, y: 0, w: 300, h: 1200 }, 720)).toBe(460);
    expect(computeInlineHeight({ x: 0, y: 0, w: 600, h: 260 }, 720)).toBe(296);
  });
});

describe('workbench helpers localize labels cleanly when t is provided', () => {
  it('renders English change groups, report titles and push failure details', () => {
    const en = createCollateI18n('en');
    const groups = buildChangeGroups([], '', en.t);
    expect(groups.map((g) => g.label)).toEqual(['Staged Changes', 'Changes', 'Untracked']);

    expect(reportTitle(report, en.t)).toBe('Staged Review Report');
    expect(
      reportTitle(
        {
          metadata: {
            reviewTarget: {
              kind: 'commit',
              items: [
                {
                  repoId: 'r1',
                  repoName: 'api',
                  commitOid: '1234567890abcdef',
                  commitSubject: 'fix',
                  fileCount: 1,
                },
              ],
            },
          },
        },
        en.t,
      ),
    ).toBe('Commit Review Report');
    expect(
      reportTargetSummary(
        {
          metadata: {
            reviewTarget: {
              kind: 'commit',
              items: [
                {
                  repoId: 'r1',
                  repoName: 'api',
                  commitOid: '1234567890abcdef',
                  commitSubject: 'fix',
                  fileCount: 1,
                },
              ],
            },
          },
        },
        en.t,
      ),
    ).toBe('api@12345678');
    expect(
      reportTitle(
        {
          metadata: {
            reviewTarget: {
              kind: 'codebase',
              items: [
                { repoId: 'r1', repoName: 'api', commitOid: null, commitSubject: null, fileCount: 2 },
                { repoId: 'r2', repoName: 'web', commitOid: null, commitSubject: null, fileCount: 3 },
              ],
            },
          },
        },
        en.t,
      ),
    ).toBe('Repository Review Report');
    expect(
      reportTargetSummary(
        {
          metadata: {
            reviewTarget: {
              kind: 'codebase',
              items: [
                { repoId: 'r1', repoName: 'api', commitOid: null, commitSubject: null, fileCount: 2 },
                { repoId: 'r2', repoName: 'web', commitOid: null, commitSubject: null, fileCount: 3 },
              ],
            },
          },
        },
        en.t,
      ),
    ).toBe('api, web');
    expect(reportSkillName({ metadata: {} }, en.t)).toBe('Default Review (Built-in)');
    expect(reportSkillName({ metadata: { skillId: 'builtin:dependency-security' } }, en.t)).toBe(
      'Dependency Security Review (Built-in)',
    );

    expect(
      pushFailDetailText(
        buildPushFailContext({
          repoId: 'r1',
          repoName: 'api',
          branchName: 'main',
          fromCommit: false,
          operation: {
            id: 'op-en',
            repoId: 'r1',
            kind: 'push',
            state: 'failed',
            actualCommitOid: null,
            actualTreeOid: null,
            actualMessage: null,
            remoteName: 'origin',
            targetRef: 'refs/heads/main',
            updatedAt: '2026-11-28T00:00:00Z',
            error: {
              code: 'GIT_TIMEOUT',
              message: 'raw',
              i18nKey: 'git.writeTimeout',
              retry: 'after-user-action',
            },
          },
        }),
        en.t,
      ),
    ).toContain('Git write operation timed out');
  });
});

describe('commit detail popover scroll and positioning rules', () => {
  const makeNode = (children: unknown[] = []) => {
    const node = {
      contains(target: unknown): boolean {
        if (target === node) return true;
        return children.some(
          (child) =>
            child === target ||
            (typeof child === 'object' &&
              child !== null &&
              'contains' in child &&
              typeof (child as { contains: (n: unknown) => boolean }).contains === 'function' &&
              (child as { contains: (n: unknown) => boolean }).contains(target)),
        );
      },
    };
    return node;
  };

  it('ignores scrolls inside the popover and unrelated panes, closing only on anchor ancestor or root scroll', () => {
    const historySection = makeNode();
    const sidebarScroll = makeNode([historySection]);
    const popoverBody = makeNode();
    const popover = makeNode([popoverBody]);
    const workbenchScroll = makeNode();
    const docRoot = { kind: 'document' };

    expect(
      shouldCloseAnchoredPopoverOnScroll({
        target: popover,
        anchorContainer: historySection,
        popoverElement: popover,
        rootTargets: [docRoot],
      }),
    ).toBe(false);
    expect(
      shouldCloseAnchoredPopoverOnScroll({
        target: popoverBody,
        anchorContainer: historySection,
        popoverElement: popover,
        rootTargets: [docRoot],
      }),
    ).toBe(false);
    expect(
      shouldCloseAnchoredPopoverOnScroll({
        target: workbenchScroll,
        anchorContainer: historySection,
        popoverElement: popover,
        rootTargets: [docRoot],
      }),
    ).toBe(false);
    expect(
      shouldCloseAnchoredPopoverOnScroll({
        target: sidebarScroll,
        anchorContainer: historySection,
        popoverElement: popover,
        rootTargets: [docRoot],
      }),
    ).toBe(true);
    expect(
      shouldCloseAnchoredPopoverOnScroll({
        target: docRoot,
        anchorContainer: historySection,
        popoverElement: popover,
        rootTargets: [docRoot],
      }),
    ).toBe(true);
  });

  it('clamps popover top by actual height so bottom-row popovers stay aligned with the hovered row', () => {
    // 底部提交行 (y=615) 的短详情卡片 (高 140px) 应紧贴该行弹出，而不是按 52vh 预估被顶到上方形成断层
    expect(clampCommitPopoverTop(615, 140, 900)).toBe(607);
    // 贴近视口底部的提交行仍会被夹紧在状态栏上方，且底部仍覆盖锚点行
    const bottomTop = clampCommitPopoverTop(830, 140, 900);
    expect(bottomTop).toBe(726);
    expect(bottomTop + 140).toBeGreaterThan(830);
    // 极小视口不低于顶部安全距离
    expect(clampCommitPopoverTop(20, 400, 300)).toBe(48);
  });
});

describe('report line range parsing and working-tree anchor relocation', () => {
  it('parses line ranges for both snapshot and codebase reportFile links', () => {
    expect(reportFileTarget(report, './api/src/service.ts#L12-L16')).toMatchObject({
      kind: 'snapshot',
      line: 12,
      endLine: 16,
    });
    expect(reportFileTarget(report, 'src/service.ts:20-15')).toMatchObject({
      kind: 'snapshot',
      line: 15,
      endLine: 20,
    });
    const singleLine = reportFileTarget(report, 'src/service.ts#L12-L12');
    expect(singleLine).toMatchObject({ kind: 'snapshot', line: 12 });
    expect(singleLine && 'endLine' in singleLine ? singleLine.endLine : undefined).toBeUndefined();

    const codebaseReport: Report = {
      ...report,
      snapshots: [],
      metadata: {
        reviewTarget: {
          kind: 'codebase',
          items: [
            {
              repoId: 'r1',
              repoName: 'api',
              commitOid: null,
              commitSubject: null,
              fileCount: 5,
              source: 'working',
            },
          ],
        },
      },
    };
    expect(
      reportFileTarget(codebaseReport, 'src/service.ts:42:3-48:9', ['const token = verify(req);']),
    ).toEqual({
      kind: 'reportFile',
      reportId: 'report',
      repoId: 'r1',
      path: 'src/service.ts',
      line: 42,
      endLine: 48,
      anchors: ['const token = verify(req);'],
      title: 'src/service.ts',
      position: 'drawer',
      origin: 'right',
    });
  });

  it('keeps original line when anchor still matches nearby, and relocates shifted lines preserving span', () => {
    const lines = Array.from({ length: 120 }, (_, i) => `const filler_${i + 1} = ${i + 1};`);
    lines[24] = '  const token = verifySession(req.headers);';
    lines[99] = '  return finalizeOrderTransaction(orderId, tenantId);';
    const content = lines.join('\n');

    // 原行号未偏移时直接保持原位
    expect(resolveAnchoredLineRange(content, 25, 28, ['verifySession(req.headers)'])).toEqual({
      startLine: 25,
      endLine: 28,
      relocated: false,
    });

    // 上方新增 10 行导致原第 15 行偏移至第 25 行，应自动重定位并保留 3 行跨度
    expect(resolveAnchoredLineRange(content, 15, 18, ['verifySession(req.headers)'])).toEqual({
      startLine: 25,
      endLine: 28,
      relocated: true,
      originalLine: 15,
    });

    // 超过 ±50 行但锚点足够具体（>= 8 字符）时，全文件回退定位至第 100 行
    expect(
      resolveAnchoredLineRange(content, 20, 22, ['finalizeOrderTransaction(orderId, tenantId)']),
    ).toEqual({
      startLine: 100,
      endLine: 102,
      relocated: true,
      originalLine: 20,
    });

    // 短锚点（< 8 字符）超出 ±50 行窗口不做跨文件误跳，保持夹紧后的原行号
    expect(resolveAnchoredLineRange(content, 10, 10, ['tenant'])).toEqual({
      startLine: 10,
      endLine: 10,
      relocated: false,
    });

    // 过短通用词（< 6 字符）即使在 ±50 行窗口内也不做重定位，避免误跳
    expect(resolveAnchoredLineRange(content, 15, 15, ['token'])).toEqual({
      startLine: 15,
      endLine: 15,
      relocated: false,
    });
  });
});

describe('streaming Mermaid markdown gating and diagram sanitization', () => {
  it('buffers incomplete fence prefixes and hides unclosed mermaid source behind loading state', () => {
    expect(prepareStreamingMarkdown('## 概述\n\n正文内容')).toEqual({
      markdown: '## 概述\n\n正文内容',
      hasPendingMermaid: false,
    });

    // 末尾半截围栏开头不闪烁源码
    expect(prepareStreamingMarkdown('## 概述\n\n```')).toEqual({
      markdown: '## 概述',
      hasPendingMermaid: false,
    });
    expect(prepareStreamingMarkdown('## 概述\n\n```mer')).toEqual({
      markdown: '## 概述',
      hasPendingMermaid: false,
    });

    // 一旦识别到 ```mermaid 且未闭合，阻断源码并展示 Loading（含带参数变体、~~~ 围栏与 CRLF）
    expect(prepareStreamingMarkdown('## 概述\n\n```mermaid')).toEqual({
      markdown: '## 概述',
      hasPendingMermaid: true,
    });
    expect(prepareStreamingMarkdown('## 概述\r\n\r\n~~~mermaid title\r\ngraph TD\r\n  A --> B')).toEqual({
      markdown: '## 概述',
      hasPendingMermaid: true,
    });
    expect(prepareStreamingMarkdown('## 概述\n\n```mermaid\ngraph TD\n  A --> B')).toEqual({
      markdown: '## 概述',
      hasPendingMermaid: true,
    });

    // 围栏闭合后立刻放行给图表组件渲染，后续正文继续流式输出
    const closed = '## 概述\n\n```mermaid\ngraph TD\n  A --> B\n```\n\n### 风险点\n1. 权限校验';
    expect(prepareStreamingMarkdown(closed)).toEqual({
      markdown: closed,
      hasPendingMermaid: false,
    });

    // 多图表场景：第一张已闭合保留，第二张未闭合隐藏并进入 Loading
    const secondPending = `${closed}\n\n\`\`\`mermaid\nsequenceDiagram\n  A->>B: call`;
    expect(prepareStreamingMarkdown(secondPending)).toEqual({
      markdown: closed,
      hasPendingMermaid: true,
    });

    // 普通代码块（如 ts）及 4 空格缩进文本不触发流程图 Loading
    const tsCode = '示例：\n```ts\nconst x = 1;';
    expect(prepareStreamingMarkdown(tsCode)).toEqual({
      markdown: tsCode,
      hasPendingMermaid: false,
    });
    const indented = '    ```mermaid\n    graph TD';
    expect(prepareStreamingMarkdown(indented)).toEqual({
      markdown: indented,
      hasPendingMermaid: false,
    });
  });

  it('allows URLs and metadata/data labels while stripping init/frontmatter and blocking unsafe directives', () => {
    const safe = sanitizeMermaidSource(
      '---\nconfig:\n  securityLevel: loose\n---\n%%{init: {"theme": "dark"}}%%\ngraph TD\n  A["POST https://api.example.com/v1"] --> B["metadata: formData, data: null"]',
    );
    expect(safe.ok).toBe(true);
    if (safe.ok) {
      expect(safe.source).not.toContain('%%{');
      expect(safe.source).not.toContain('securityLevel');
      expect(safe.source).toContain('https://api.example.com/v1');
      expect(safe.source).toContain('metadata: formData, data: null');
    }

    // 空内容与仅含配置头的块归类为 empty，避免误报安全错误
    expect(sanitizeMermaidSource('   ')).toEqual({ ok: false, reason: 'empty' });
    expect(sanitizeMermaidSource('%%{init: {"theme": "dark"}}%%')).toEqual({ ok: false, reason: 'empty' });

    // 长度阈值边界（16000 允许，16001 拒绝）
    const atLimit = `graph TD\n${'A'.repeat(DIAGRAM_MAX_SOURCE_LENGTH - 9)}`;
    expect(atLimit.length).toBe(DIAGRAM_MAX_SOURCE_LENGTH);
    expect(sanitizeMermaidSource(atLimit).ok).toBe(true);
    expect(sanitizeMermaidSource(`${atLimit}B`)).toEqual({ ok: false, reason: 'too_large' });

    // 拦截行首/分号后 click 与危险协议
    expect(sanitizeMermaidSource('graph TD\n  A --> B\n  click A callback')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD; A-->B; click A cb')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD\n  A[javascript:alert(1)]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD\n  A[vbscript:msgbox(1)]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD\n  A[data:text/html;base64,abc]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD\n  A[data:image/svg+xml;base64,abc]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    // 放行节点文案中提及协议名称的普通说明，同时继续拦截真实伪协议载荷与 HTML 属性
    expect(
      sanitizeMermaidSource(
        'flowchart TD\n  B["安全校验：剥离 frontmatter 与 init 指令、拦截 click 及 javascript: 协议、长度上限"]',
      ).ok,
    ).toBe(true);
    expect(sanitizeMermaidSource('graph TD\n  A[href="javascript: 1"]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
    expect(sanitizeMermaidSource('graph TD\n  A[data:application/javascript,alert(1)]')).toEqual({
      ok: false,
      reason: 'unsafe',
    });
  });

  it('repairs common LLM Mermaid syntax issues without breaking special node shapes or clean charts', () => {
    const raw =
      'flowchart TD\n  A[parse(req)<br/>Map<string, any>] --> DB[(Database)] --> T[/Trap/] --> B[\\Back\\]';
    expect(repairMermaidSyntax(raw)).toBe(
      'flowchart TD\n  A["parse(req)\nMap<string, any>"] --> DB[(Database)] --> T[/Trap/] --> B[\\Back\\]',
    );
    // 无需修复时返回 null 契约
    expect(repairMermaidSyntax('flowchart TD\n  A["ok"] --> B["done"]')).toBeNull();
    // 智能引号规范化；非 flowchart 不做节点括号包裹
    expect(repairMermaidSyntax('sequenceDiagram\n  A->>B: “hello(1)”')).toBe(
      'sequenceDiagram\n  A->>B: "hello(1)"',
    );
    expect(repairMermaidSyntax('sequenceDiagram\n  A->>B: call(1)')).toBeNull();

    // 回归：含中文双引号的节点、以右括号结尾的节点、菱形内引号/斜杠以及含斜杠/全角括号的裸 subgraph 标题
    const catPlanet = [
      'graph TD',
      '    A[Frontend (Next.js)] --> C[本次变更: 不再额外查询<br/>该结果原本从未被使用]',
      '    G2 --> H[按“当前用户是否为作者或行星主人”计算可删除标记]',
      '    H --> I{状态为“已删”/空?}',
      '    subgraph 前端渲染路径（本次仅改名/删死代码）',
      '      K[行星详情弹窗渲染] --> K1[shared 形参改名 _shared<br/>渲染结果不变]',
      '    end',
    ].join('\n');
    expect(repairMermaidSyntax(catPlanet)).toBe(
      [
        'graph TD',
        '    A["Frontend (Next.js)"] --> C["本次变更: 不再额外查询\n该结果原本从未被使用"]',
        `    G2 --> H["按'当前用户是否为作者或行星主人'计算可删除标记"]`,
        `    H --> I{"状态为'已删'/空?"}`,
        '    subgraph sg_1["前端渲染路径（本次仅改名/删死代码）"]',
        '      K[行星详情弹窗渲染] --> K1["shared 形参改名 _shared\n渲染结果不变"]',
        '    end',
      ].join('\n'),
    );

    // 回归：保留官方 `subgraph id [title]` 与 `subgraph sg1 ["标题"]` 写法，不误改写 id；
    // 同时保护已加引号节点内的 `{...}` 以及裸 subgraph 标题内的 `]` 不被二次破坏
    expect(
      repairMermaidSyntax(
        [
          'flowchart TD',
          '  subgraph ide1 [one]',
          '    A[ok]',
          '  end',
          '  subgraph sg1 ["标题"]',
          '    C["数组 arr{index:0}取值"] --> D[foo(1)]',
          '  end',
          '  subgraph 说明 arr] 补充',
          '    E[done]',
          '  end',
        ].join('\n'),
      ),
    ).toBe(
      [
        'flowchart TD',
        '  subgraph ide1 [one]',
        '    A[ok]',
        '  end',
        '  subgraph sg1 ["标题"]',
        '    C["数组 arr{index:0}取值"] --> D["foo(1)"]',
        '  end',
        '  subgraph sg_1["说明 arr] 补充"]',
        '    E[done]',
        '  end',
      ].join('\n'),
    );
  });
});

describe('completion switch decision when viewing history during an active review', () => {
  const completed = { workspaceId: 'ws-a', reportId: 'rep-new' };

  it('defers switch when completed review belongs to a background workspace', () => {
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-b',
        currentSelectedReport: null,
        hasActiveDiffPreview: false,
      }),
    ).toEqual({ kind: 'defer_workspace', workspaceId: 'ws-a', reportId: 'rep-new' });
  });

  it('auto-switches directly when on the live running view or cross-workspace stale selection', () => {
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: null,
        hasActiveDiffPreview: false,
      }),
    ).toEqual({ kind: 'auto_switch', reportId: 'rep-new', previousReportId: null });
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: { workspaceId: 'ws-other', reportId: 'rep-x' },
        hasActiveDiffPreview: false,
      }),
    ).toEqual({ kind: 'auto_switch', reportId: 'rep-new', previousReportId: null });
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: { workspaceId: 'ws-a', reportId: 'rep-new' },
        hasActiveDiffPreview: true,
      }),
    ).toEqual({ kind: 'auto_switch', reportId: 'rep-new', previousReportId: null });
  });

  it('auto-switches with undo reference when reading a historical report without diff drawer', () => {
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: { workspaceId: 'ws-a', reportId: 'rep-old' },
        hasActiveDiffPreview: false,
      }),
    ).toEqual({ kind: 'auto_switch', reportId: 'rep-new', previousReportId: 'rep-old' });
  });

  it('shows non-intrusive banner whenever a diff drawer is open (history report or staged/ready view)', () => {
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: { workspaceId: 'ws-a', reportId: 'rep-old' },
        hasActiveDiffPreview: true,
      }),
    ).toEqual({ kind: 'banner', reportId: 'rep-new' });
    expect(
      resolveCompletionSwitch({
        completed,
        activeWorkspaceId: 'ws-a',
        currentSelectedReport: null,
        hasActiveDiffPreview: true,
      }),
    ).toEqual({ kind: 'banner', reportId: 'rep-new' });
  });
});

describe('formatDuration formats elapsed review time cleanly', () => {
  it('formats sub-minute, minute-range with padded seconds, hour-range, subSecond and invalid inputs', () => {
    expect(formatDuration(0)).toBe('0s');
    expect(formatDuration(-5000)).toBe('0s');
    expect(formatDuration(Number.NaN)).toBe('0s');
    expect(formatDuration(Number.POSITIVE_INFINITY)).toBe('0s');
    expect(formatDuration(999)).toBe('0s');
    expect(formatDuration(8_900)).toBe('8s');
    expect(formatDuration(59_999)).toBe('59s');
    expect(formatDuration(60_000)).toBe('1m 00s');
    expect(formatDuration(65_000)).toBe('1m 05s');
    expect(formatDuration(144_800)).toBe('2m 24s');
    expect(formatDuration(3_599_999)).toBe('59m 59s');
    expect(formatDuration(3_600_000)).toBe('1h 00m 00s');
    expect(formatDuration(3_665_000)).toBe('1h 01m 05s');

    expect(formatDuration(0, { subSecond: true })).toBe('0s');
    expect(formatDuration(50, { subSecond: true })).toBe('0.1s');
    expect(formatDuration(400, { subSecond: true })).toBe('0.4s');
    expect(formatDuration(1_500, { subSecond: true })).toBe('1s');
  });
});

describe('formatScopeChipLabels shows basenames and disambiguates collisions cleanly', () => {
  it('keeps unique deep paths compact as bare filenames and adds minimal distinguishing hints on collision', () => {
    expect(
      formatScopeChipLabels([
        { path: 'a/b/c/HtTodoTeamTaskController.java', repoName: 'Server' },
        { path: 'a/b/c/HtTodoTeamTaskMapper.java', repoName: 'Server' },
      ]),
    ).toEqual([{ name: 'HtTodoTeamTaskController.java' }, { name: 'HtTodoTeamTaskMapper.java' }]);

    expect(
      formatScopeChipLabels([
        { path: 'src/modules/todo/controller/index.ts' },
        { path: 'src/modules/todo/mapper/index.ts' },
      ]),
    ).toEqual([
      { name: 'index.ts', hint: '…/controller' },
      { name: 'index.ts', hint: '…/mapper' },
    ]);

    expect(
      formatScopeChipLabels([
        { path: 'src/index.ts', repoName: 'api' },
        { path: 'src/index.ts', repoName: 'web' },
      ]),
    ).toEqual([
      { name: 'index.ts', hint: 'api/src' },
      { name: 'index.ts', hint: 'web/src' },
    ]);
  });
});

describe('polling backoff, review throttling and status signature helpers', () => {
  it('detects active review tasks across workspaces', () => {
    expect(hasActiveReviewTask({})).toBe(false);
    expect(
      hasActiveReviewTask({
        ws1: [{ taskId: 't1', workspaceId: 'ws1', state: 'completed' }],
      }),
    ).toBe(false);
    expect(
      hasActiveReviewTask({
        ws1: [{ taskId: 't1', workspaceId: 'ws1', state: 'completed' }],
        ws2: [{ taskId: 't2', workspaceId: 'ws2', state: 'running' }],
      }),
    ).toBe(true);
    // 多窗口按当前窗口工作空间检查时，其他工作空间的运行态不干扰本窗口。
    expect(
      hasActiveReviewTask(
        {
          ws1: [{ taskId: 't1', workspaceId: 'ws1', state: 'completed' }],
          ws2: [{ taskId: 't2', workspaceId: 'ws2', state: 'running' }],
        },
        'ws1',
      ),
    ).toBe(false);
    expect(
      hasActiveReviewTask(
        {
          ws1: [{ taskId: 't1', workspaceId: 'ws1', state: 'completed' }],
          ws2: [{ taskId: 't2', workspaceId: 'ws2', state: 'running' }],
        },
        'ws2',
      ),
    ).toBe(true);
  });

  it('throttles to 30s during active review, backs off when unchanged and resets on change', () => {
    expect(nextPollDelayMs({ currentMs: POLL_BASE_MS, changed: true, reviewActive: true })).toBe(
      POLL_REVIEW_MS,
    );
    const d1 = nextPollDelayMs({ currentMs: POLL_BASE_MS, changed: false, reviewActive: false });
    const d2 = nextPollDelayMs({ currentMs: d1, changed: false, reviewActive: false });
    const d3 = nextPollDelayMs({ currentMs: d2, changed: false, reviewActive: false });
    const d4 = nextPollDelayMs({ currentMs: d3, changed: false, reviewActive: false });
    expect([d1, d2, d3, d4]).toEqual([8_000, 16_000, POLL_MAX_MS, POLL_MAX_MS]);
    expect(nextPollDelayMs({ currentMs: POLL_MAX_MS, changed: true, reviewActive: false })).toBe(
      POLL_BASE_MS,
    );
  });

  it('changes workspaceStatusSignature on fingerprint, conflict or upstream delta', () => {
    const sig1 = workspaceStatusSignature(['repo'], { repo: status });
    const sigSame = workspaceStatusSignature(['repo'], { repo: { ...status } });
    expect(sig1).toBe(sigSame);
    const sigFp = workspaceStatusSignature(['repo'], {
      repo: { ...status, expected: { ...status.expected, fingerprint: 'second' } },
    });
    expect(sigFp).not.toBe(sig1);
    const sigUp = workspaceStatusSignature(['repo'], {
      repo: {
        ...status,
        upstream: { remote: 'origin', targetRef: 'refs/heads/main', ahead: 1, behind: 0 },
      },
    });
    expect(sigUp).not.toBe(sig1);
  });

  it('splits nested and root display paths and maps snapshot file glyphs consistently', () => {
    expect(splitDisplayPath('packages/order/src/controllers/OrderController.ts')).toEqual({
      base: 'OrderController.ts',
      dir: 'packages/order/src/controllers',
    });
    expect(splitDisplayPath('.github/workflows/desktop.yml')).toEqual({
      base: 'desktop.yml',
      dir: '.github/workflows',
    });
    expect(splitDisplayPath('a\\b\\file.rs')).toEqual({
      base: 'file.rs',
      dir: 'a/b',
    });
    expect(splitDisplayPath('package.json')).toEqual({
      base: 'package.json',
      dir: '',
    });
    expect(snapshotFileGlyph('added')).toEqual({ letter: 'A', kind: 'added' });
    expect(snapshotFileGlyph('modified')).toEqual({ letter: 'M', kind: 'modified' });
    expect(snapshotFileGlyph('deleted')).toEqual({ letter: 'D', kind: 'deleted' });
    expect(snapshotFileGlyph('renamed')).toEqual({ letter: 'R', kind: 'renamed' });
    expect(snapshotFileGlyph('copied')).toEqual({ letter: 'C', kind: 'added' });
    expect(snapshotFileGlyph('typechanged')).toEqual({ letter: 'T', kind: 'modified' });
  });
});

describe('multi-repo history PaneView layout, sash resizing and auto-scroll pagination', () => {
  it('expands 1~2 repos by default, caps 3+ repos at 2 prioritizing active repo, and preserves user toggles', () => {
    expect([...resolveHistoryExpandedRepos(['r1'], null)]).toEqual(['r1']);
    expect([...resolveHistoryExpandedRepos(['r1', 'r2'], null)]).toEqual(['r1', 'r2']);
    expect([...resolveHistoryExpandedRepos(['r1', 'r2', 'r3', 'r4'], null, 'r3')]).toEqual(['r3', 'r1']);

    // 用户手动折叠了既有仓库 r1 后，重扫发现新仓库 r3 时保留 r1 折叠状态，仅在未达上限时展开新仓库
    const preserved = resolveHistoryExpandedRepos(
      ['r1', 'r2', 'r3'],
      new Set(['r2']),
      'r2',
      2,
      new Set(['r1', 'r2']),
    );
    expect([...preserved]).toEqual(['r2', 'r3']);

    // 已有 2 仓展开时，新发现仓库默认折叠不打断当前视野
    const capped = resolveHistoryExpandedRepos(
      ['r1', 'r2', 'r3'],
      new Set(['r1', 'r2']),
      'r1',
      2,
      new Set(['r1', 'r2']),
    );
    expect([...capped]).toEqual(['r1', 'r2']);
  });

  it('pairs each expanded pane with the next expanded pane below for sash resizing across collapsed gaps', () => {
    expect(findHistorySashTarget([true], 0)).toBe(-1);
    expect(findHistorySashTarget([true, true], 0)).toBe(1);
    expect(findHistorySashTarget([true, true], 1)).toBe(-1);
    // 中间仓库折叠时，上方展开仓直接与下方下一个展开仓配对
    expect(findHistorySashTarget([true, false, true], 0)).toBe(2);
    expect(findHistorySashTarget([true, false, true], 1)).toBe(-1);
    expect(findHistorySashTarget([false, true, true], 0)).toBe(-1);
    expect(findHistorySashTarget([false, true, true], 1)).toBe(2);
  });

  it('redistributes weights between adjacent panes while preserving total weight and clamping minHeight', () => {
    const resized = resizeAdjacentPaneWeights({
      weights: [1, 1, 1],
      firstIndex: 0,
      secondIndex: 1,
      firstHeight: 240,
      secondHeight: 240,
      deltaY: 60,
      minHeight: 160,
    });
    expect(resized[0]).toBeCloseTo(1.25, 4);
    expect(resized[1]).toBeCloseTo(0.75, 4);
    expect(resized[2]).toBe(1);
    expect(resized[0] + resized[1]).toBeCloseTo(2, 4);

    // 超出边界时严格钳制在 minHeight，不把相邻面板压扁
    const clamped = resizeAdjacentPaneWeights({
      weights: [1, 1],
      firstIndex: 0,
      secondIndex: 1,
      firstHeight: 240,
      secondHeight: 240,
      deltaY: 200,
      minHeight: 160,
    });
    expect(clamped[0]).toBeCloseTo(2 * (320 / 480), 4);
    expect(clamped[1]).toBeCloseTo(2 * (160 / 480), 4);
  });

  it('gates automatic scroll pagination by cursor, loading state, error state and guardrail limit', () => {
    expect(
      shouldAutoLoadHistoryPage({ hasCursor: true, loading: false, loadedCount: 100, hasError: false }),
    ).toBe(true);
    expect(
      shouldAutoLoadHistoryPage({ hasCursor: false, loading: false, loadedCount: 100, hasError: false }),
    ).toBe(false);
    expect(
      shouldAutoLoadHistoryPage({ hasCursor: true, loading: true, loadedCount: 100, hasError: false }),
    ).toBe(false);
    expect(
      shouldAutoLoadHistoryPage({ hasCursor: true, loading: false, loadedCount: 100, hasError: true }),
    ).toBe(false);
    expect(
      shouldAutoLoadHistoryPage({
        hasCursor: true,
        loading: false,
        loadedCount: HISTORY_AUTO_LOAD_LIMIT,
        hasError: false,
      }),
    ).toBe(false);
  });
});

describe('multi-model independent review selection and batch task helpers', () => {
  const sampleProfiles: Profile[] = [
    {
      id: 'p-openai',
      name: 'OpenAI',
      version: 1,
      hasKey: true,
      config: {
        provider: 'compatible',
        baseUrl: 'https://api.openai.com/v1',
        model: 'gpt-5',
        models: ['gpt-5', 'gpt-5-mini'],
        authMode: 'stored',
        maxInputBytes: 200000,
        maxOutputTokens: 4096,
        maxToolCalls: 20,
        timeoutSeconds: 120,
        exclusions: [],
        thinking: 'default',
      },
    },
    {
      id: 'p-anthropic',
      name: 'Anthropic',
      version: 1,
      hasKey: true,
      config: {
        provider: 'compatible',
        baseUrl: 'https://api.anthropic.com',
        model: 'claude-sonnet-4-5',
        models: ['claude-sonnet-4-5', 'claude-opus-4-1'],
        authMode: 'stored',
        maxInputBytes: 200000,
        maxOutputTokens: 4096,
        maxToolCalls: 20,
        timeoutSeconds: 120,
        exclusions: [],
        thinking: 'default',
      },
    },
  ];

  it('sanitizes persisted selectedModels by filtering removed models, deduplicating, and falling back', () => {
    const cleaned = sanitizeSelectedModels(
      [
        { profileId: 'p-openai', model: 'gpt-5' },
        { profileId: 'p-openai', model: 'gpt-5' },
        { profileId: 'p-openai', model: 'removed-model' },
        { profileId: 'missing-profile', model: 'gpt-5' },
        { profileId: 'p-anthropic', model: 'claude-sonnet-4-5' },
      ],
      sampleProfiles,
    );
    expect(cleaned).toEqual([
      { profileId: 'p-openai', model: 'gpt-5' },
      { profileId: 'p-anthropic', model: 'claude-sonnet-4-5' },
    ]);

    const withFallback = sanitizeSelectedModels([], sampleProfiles, {
      profileId: 'p-anthropic',
      model: 'claude-opus-4-1',
    });
    expect(withFallback).toEqual([{ profileId: 'p-anthropic', model: 'claude-opus-4-1' }]);
  });

  it('toggles selected models while enforcing minimum 1 and maximum model limit', () => {
    const start = [{ profileId: 'p-openai', model: 'gpt-5' }];
    const minBlocked = toggleSelectedModel(start, { profileId: 'p-openai', model: 'gpt-5' });
    expect(minBlocked.status).toBe('min_one');
    expect(minBlocked.next).toEqual(start);

    const added = toggleSelectedModel(start, { profileId: 'p-anthropic', model: 'claude-sonnet-4-5' });
    expect(added.status).toBe('added');
    expect(added.next).toHaveLength(2);

    const removed = toggleSelectedModel(added.next, { profileId: 'p-openai', model: 'gpt-5' });
    expect(removed.status).toBe('removed');
    expect(removed.next).toEqual([{ profileId: 'p-anthropic', model: 'claude-sonnet-4-5' }]);

    const atLimit = Array.from({ length: MAX_MULTI_REVIEW_MODELS }, (_, idx) => ({
      profileId: 'p-openai',
      model: `m-${idx}`,
    }));
    const capped = toggleSelectedModel(atLimit, { profileId: 'p-anthropic', model: 'claude-opus-4-1' });
    expect(capped.status).toBe('max_reached');
    expect(capped.next).toHaveLength(MAX_MULTI_REVIEW_MODELS);
  });

  it('tracks multiple concurrent workspace review tasks and consumes settled batch tasks together', () => {
    const batchTasks: Task[] = [
      {
        taskId: 't-1',
        reviewId: 't-1',
        workspaceId: 'ws-1',
        batchId: 'batch-1',
        model: 'gpt-5',
        state: 'completed',
        reportId: 'rep-1',
      },
      {
        taskId: 't-2',
        reviewId: 't-2',
        workspaceId: 'ws-1',
        batchId: 'batch-1',
        model: 'claude-sonnet-4-5',
        state: 'running',
      },
      {
        taskId: 't-3',
        reviewId: 't-3',
        workspaceId: 'ws-1',
        batchId: 'batch-1',
        model: 'gemini-2.5-pro',
        state: 'failed',
      },
      {
        taskId: 't-4',
        reviewId: 't-4',
        workspaceId: 'ws-1',
        batchId: 'batch-1',
        model: 'deepseek-r1',
        state: 'completed',
        reportId: 'rep-4',
      },
    ];

    expect(activeWorkspaceReviewTasks(batchTasks).map((t) => t.taskId)).toEqual(['t-2']);

    const { settled, nextPending } = consumeSettledSessionTasks(
      new Set(['t-1', 't-2', 't-3', 't-4']),
      batchTasks,
    );
    expect(settled.map((t) => [t.taskId, t.state, t.reportId])).toEqual([
      ['t-1', 'completed', 'rep-1'],
      ['t-3', 'failed', undefined],
      ['t-4', 'completed', 'rep-4'],
    ]);
    expect([...nextPending]).toEqual(['t-2']);
  });

  it('retains incomplete models after batch settlement and supports post-batch single-model retry on the same snapshot', () => {
    const tA: Task = {
      taskId: 't-a',
      workspaceId: 'ws-1',
      batchId: 'batch-1',
      profileId: 'p-openai',
      model: 'gpt-5',
      state: 'running',
      snapshotIds: ['snap-shared'],
    };
    const tB: Task = {
      taskId: 't-b',
      workspaceId: 'ws-1',
      batchId: 'batch-1',
      profileId: 'p-anthropic',
      model: 'claude-sonnet-4-5',
      state: 'running',
      snapshotIds: ['snap-shared'],
    };
    const tC: Task = {
      taskId: 't-c',
      workspaceId: 'ws-1',
      batchId: 'batch-1',
      profileId: 'p-openai',
      model: 'gpt-5-mini',
      state: 'running',
      snapshotIds: ['snap-shared'],
    };

    let tracker = createSessionBatchTracker('batch-1', 'ws-1', [tA, tB, tC]);

    // A 先完成，B 和 C 仍在运行
    const step1 = settleSessionBatchTask({
      batch: tracker,
      item: { ...tA, state: 'completed', reportId: 'rep-a' },
      workspaceTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, tB, tC],
      focusedTaskId: 't-a',
    });
    expect(step1.kind).toBe('running');
    tracker = step1.nextBatch;

    // B 失败（网络超时），C 仍在运行
    const failedB: Task = {
      ...tB,
      state: 'failed',
      error: { code: 'TIMEOUT', message: 'Request timed out', retry: 'retryable' },
    };
    const step2 = settleSessionBatchTask({
      batch: tracker,
      item: failedB,
      workspaceTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, failedB, tC],
      focusedTaskId: 't-a',
    });
    expect(step2.kind).toBe('running');
    tracker = step2.nextBatch;

    // C 完成 -> 整批结算，但因为 B 失败，retainBatch 必须为 true 以保留单路重试入口与错误详情
    const doneC: Task = { ...tC, state: 'completed', reportId: 'rep-c' };
    const step3 = settleSessionBatchTask({
      batch: tracker,
      item: doneC,
      workspaceTasks: [
        // 模拟 SQLite 轮询读回缺少 batchId/model/profileId 的旧记录
        { taskId: 't-a', workspaceId: 'ws-1', state: 'completed', reportId: 'rep-a' },
        { taskId: 't-b', workspaceId: 'ws-1', state: 'failed' },
        doneC,
      ],
      focusedTaskId: 't-a',
    });
    expect(step3.kind).toBe('settled');
    if (step3.kind !== 'settled') throw new Error('expected settled');
    expect(step3.targetReportId).toBe('rep-a');
    expect(step3.completedCount).toBe(2);
    expect(step3.retainBatch).toBe(true);
    expect(step3.incompleteTasks).toHaveLength(1);
    expect(step3.incompleteTasks[0].model).toBe('claude-sonnet-4-5');
    expect(step3.incompleteTasks[0].profileId).toBe('p-anthropic');
    expect(step3.incompleteTasks[0].error?.code).toBe('TIMEOUT');
    expect(batchReusableSnapshotIds(step3.nextBatch, step3.incompleteTasks[0])).toEqual(['snap-shared']);

    // 结算后对 B 发起单路重试 -> 原位替换 t-b，隐藏旧失败任务，再跑完后所有模型全部完成并释放批次
    const retryB: Task = {
      taskId: 't-b2',
      workspaceId: 'ws-1',
      batchId: 'batch-1',
      profileId: 'p-anthropic',
      model: 'claude-sonnet-4-5',
      state: 'running',
      snapshotIds: ['snap-shared'],
    };
    const afterRetry = registerBatchRetry(step3.nextBatch, 't-b', retryB);
    expect(resolveBatchVisibleTasks(afterRetry).map((t) => t.taskId)).toEqual(['t-a', 't-b2', 't-c']);
    expect(batchIncompleteTasks(afterRetry)).toHaveLength(0);

    const step4 = settleSessionBatchTask({
      batch: afterRetry,
      item: { ...retryB, state: 'completed', reportId: 'rep-b2' },
      workspaceTasks: [{ ...retryB, state: 'completed', reportId: 'rep-b2' }],
      focusedTaskId: 't-b2',
    });
    expect(step4.kind).toBe('settled');
    if (step4.kind !== 'settled') throw new Error('expected settled');
    expect(step4.targetReportId).toBe('rep-b2');
    expect(step4.completedCount).toBe(3);
    expect(step4.retainBatch).toBe(false);
    expect(step4.invalidateReportIds.sort()).toEqual(['rep-a', 'rep-b2', 'rep-c']);
  });

  it('prunes reports deleted mid-batch so settlement never auto-opens a deleted report', () => {
    const tA: Task = {
      taskId: 't-a',
      workspaceId: 'ws-1',
      batchId: 'batch-del',
      profileId: 'p-openai',
      model: 'gpt-5',
      state: 'running',
    };
    const tB: Task = {
      taskId: 't-b',
      workspaceId: 'ws-1',
      batchId: 'batch-del',
      profileId: 'p-anthropic',
      model: 'claude-sonnet-4-5',
      state: 'running',
    };
    let tracker = createSessionBatchTracker('batch-del', 'ws-1', [tA, tB]);

    // A 先完成产出 rep-a，且当前焦点停留在 t-a
    const mid = settleSessionBatchTask({
      batch: tracker,
      item: { ...tA, state: 'completed', reportId: 'rep-a' },
      workspaceTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, tB],
      focusedTaskId: 't-a',
    });
    expect(mid.kind).toBe('running');
    tracker = mid.nextBatch;

    // 批次尚未结束时，用户从左侧报告历史删除了 rep-a
    const prunedMap = pruneDeletedBatchReports({ 'batch-del': tracker }, new Set(['rep-a']));
    tracker = prunedMap['batch-del'];
    expect(tracker.completedByTask).toEqual({});
    expect(tracker.tasksById['t-a'].reportId).toBeNull();

    // B 随后完成产出 rep-b -> 结算绝不能打开已删除的 rep-a，必须落到存活的 rep-b 且数量为 1
    const settled = settleSessionBatchTask({
      batch: tracker,
      item: { ...tB, state: 'completed', reportId: 'rep-b' },
      workspaceTasks: [
        { ...tA, state: 'completed', reportId: null },
        { ...tB, state: 'completed', reportId: 'rep-b' },
      ],
      focusedTaskId: 't-a',
    });
    expect(settled.kind).toBe('settled');
    if (settled.kind !== 'settled') throw new Error('expected settled');
    expect(settled.targetReportId).toBe('rep-b');
    expect(settled.completedCount).toBe(1);
    expect(settled.retainBatch).toBe(false);
  });

  it('retains all-failed batch for per-model inspection and retry, while dismissing all-cancelled batch cleanly', () => {
    const tA: Task = {
      taskId: 't-a',
      workspaceId: 'ws-1',
      batchId: 'batch-fail',
      profileId: 'p-openai',
      model: 'gpt-5',
      state: 'running',
    };
    const tB: Task = {
      taskId: 't-b',
      workspaceId: 'ws-1',
      batchId: 'batch-fail',
      profileId: 'p-anthropic',
      model: 'claude-sonnet-4-5',
      state: 'running',
    };
    const failedA: Task = {
      ...tA,
      state: 'failed',
      error: { code: 'RATE_LIMITED', message: '429', retry: 'retryable' },
    };
    const failedB: Task = {
      ...tB,
      state: 'failed',
      error: { code: 'AUTH_REQUIRED', message: '401', retry: 'user_action' },
    };

    let failTracker = createSessionBatchTracker('batch-fail', 'ws-1', [tA, tB]);
    const f1 = settleSessionBatchTask({
      batch: failTracker,
      item: failedA,
      workspaceTasks: [failedA, tB],
      focusedTaskId: 't-a',
    });
    expect(f1.kind).toBe('running');
    failTracker = f1.nextBatch;

    const f2 = settleSessionBatchTask({
      batch: failTracker,
      item: failedB,
      workspaceTasks: [failedA, failedB],
      focusedTaskId: 't-a',
    });
    expect(f2.kind).toBe('settled');
    if (f2.kind !== 'settled') throw new Error('expected settled');
    expect(f2.targetReportId).toBeNull();
    expect(f2.completedCount).toBe(0);
    expect(f2.hasFailed).toBe(true);
    expect(f2.retainBatch).toBe(true);
    expect(f2.incompleteTasks.map((t) => [t.model, t.error?.code])).toEqual([
      ['gpt-5', 'RATE_LIMITED'],
      ['claude-sonnet-4-5', 'AUTH_REQUIRED'],
    ]);

    // 全部手动停止且无报告 -> 不保留失败视图，干净返回准备页
    let cancelTracker = createSessionBatchTracker('batch-cancel', 'ws-1', [
      { ...tA, batchId: 'batch-cancel' },
      { ...tB, batchId: 'batch-cancel' },
    ]);
    const c1 = settleSessionBatchTask({
      batch: cancelTracker,
      item: { ...tA, batchId: 'batch-cancel', state: 'cancelled' },
      workspaceTasks: [
        { ...tA, batchId: 'batch-cancel', state: 'cancelled' },
        { ...tB, batchId: 'batch-cancel', state: 'running' },
      ],
      focusedTaskId: 't-a',
    });
    expect(c1.kind).toBe('running');
    cancelTracker = c1.nextBatch;

    const c2 = settleSessionBatchTask({
      batch: cancelTracker,
      item: { ...tB, batchId: 'batch-cancel', state: 'cancelled' },
      workspaceTasks: [
        { ...tA, batchId: 'batch-cancel', state: 'cancelled' },
        { ...tB, batchId: 'batch-cancel', state: 'cancelled' },
      ],
      focusedTaskId: 't-a',
    });
    expect(c2.kind).toBe('settled');
    if (c2.kind !== 'settled') throw new Error('expected settled');
    expect(c2.completedCount).toBe(0);
    expect(c2.hasFailed).toBe(false);
    expect(c2.retainBatch).toBe(false);
  });

  it('builds unified top toolbar tabs for mixed completed/failed/stopped/resuming models and supports in-place resume', () => {
    const tA: Task = {
      taskId: 't-a',
      workspaceId: 'ws-1',
      batchId: 'batch-u',
      profileId: 'p-1',
      model: 'claude-sonnet-4',
      state: 'running',
      snapshotIds: ['snap-1'],
    };
    const tB: Task = {
      taskId: 't-b',
      workspaceId: 'ws-1',
      batchId: 'batch-u',
      profileId: 'p-2',
      model: 'gemini-2.5-pro',
      state: 'running',
      snapshotIds: ['snap-1'],
    };

    let tracker = createSessionBatchTracker('batch-u', 'ws-1', [tA, tB]);
    const stepA = settleSessionBatchTask({
      batch: tracker,
      item: { ...tA, state: 'completed', reportId: 'rep-a' },
      workspaceTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, tB],
      focusedTaskId: 't-a',
    });
    expect(stepA.kind).toBe('running');
    tracker = stepA.nextBatch;

    const failedB: Task = {
      ...tB,
      state: 'failed',
      resumable: true,
      elapsedMs: 612_000,
      toolCalls: 24,
      error: { code: 'RATE_LIMITED', message: 'HTTP 429', retry: 'retryable' },
    };
    const settled = settleSessionBatchTask({
      batch: tracker,
      item: failedB,
      workspaceTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, failedB],
      focusedTaskId: 't-a',
    });
    expect(settled.kind).toBe('settled');
    if (settled.kind !== 'settled') throw new Error('expected settled');
    expect(settled.retainBatch).toBe(true);

    // 1 成功 + 1 报错：顶栏依然保留 2 个模型 Tab，不再退回独立横幅
    const tabsAfterFail = resolveBatchToolbarTabs({
      tracker: settled.nextBatch,
      liveTasks: [{ ...tA, state: 'completed', reportId: 'rep-a' }, failedB],
    });
    expect(tabsAfterFail.map((tab) => [tab.kind, tab.model, tab.state])).toEqual([
      ['report', 'claude-sonnet-4', 'completed'],
      ['task', 'gemini-2.5-pro', 'failed'],
    ]);

    // 原位续跑 t-b：顺序不变、清除错误、进入 running
    const resumed = registerBatchResume(settled.nextBatch, {
      ...tB,
      state: 'running',
      elapsedMs: 612_000,
    });
    expect(resumed.taskOrder).toEqual(['t-a', 't-b']);
    expect(resumed.pendingTaskIds).toEqual(['t-b']);
    expect(resumed.tasksById['t-b'].error).toBeUndefined();
    expect(resumed.tasksById['t-b'].elapsedMs).toBe(612_000);

    const tabsWhileResuming = resolveBatchToolbarTabs({ tracker: resumed });
    expect(tabsWhileResuming.map((tab) => [tab.kind, tab.model, tab.state])).toEqual([
      ['report', 'claude-sonnet-4', 'completed'],
      ['task', 'gemini-2.5-pro', 'running'],
    ]);

    // 续跑完成产出 rep-b -> 顶栏两份均为 report，retainBatch 收敛为 false
    const finalSettle = settleSessionBatchTask({
      batch: resumed,
      item: { ...tB, state: 'completed', reportId: 'rep-b' },
      workspaceTasks: [{ ...tB, state: 'completed', reportId: 'rep-b' }],
      focusedTaskId: 't-b',
    });
    expect(finalSettle.kind).toBe('settled');
    if (finalSettle.kind !== 'settled') throw new Error('expected settled');
    expect(finalSettle.retainBatch).toBe(false);
    expect(finalSettle.completedCount).toBe(2);

    // 历史会话无 tracker 时回退使用 report.batchReports
    const historyTabs = resolveBatchToolbarTabs({
      tracker: null,
      reportBatchReports: [
        { id: 'rep-a', model: 'claude-sonnet-4' },
        { id: 'rep-b', model: 'gemini-2.5-pro' },
      ],
    });
    expect(historyTabs.map((tab) => [tab.kind, tab.model, tab.state])).toEqual([
      ['report', 'claude-sonnet-4', 'completed'],
      ['report', 'gemini-2.5-pro', 'completed'],
    ]);

    // 全部手动停止但带有断点（resumable: true）-> 保留批次视图以便继续
    let stopTracker = createSessionBatchTracker('batch-stop', 'ws-1', [
      { ...tA, batchId: 'batch-stop' },
      { ...tB, batchId: 'batch-stop' },
    ]);
    const s1 = settleSessionBatchTask({
      batch: stopTracker,
      item: { ...tA, batchId: 'batch-stop', state: 'cancelled', resumable: true },
      workspaceTasks: [
        { ...tA, batchId: 'batch-stop', state: 'cancelled', resumable: true },
        { ...tB, batchId: 'batch-stop', state: 'running' },
      ],
      focusedTaskId: 't-a',
    });
    stopTracker = s1.nextBatch;
    const s2 = settleSessionBatchTask({
      batch: stopTracker,
      item: { ...tB, batchId: 'batch-stop', state: 'cancelled', resumable: true },
      workspaceTasks: [
        { ...tA, batchId: 'batch-stop', state: 'cancelled', resumable: true },
        { ...tB, batchId: 'batch-stop', state: 'cancelled', resumable: true },
      ],
      focusedTaskId: 't-a',
    });
    expect(s2.kind).toBe('settled');
    if (s2.kind !== 'settled') throw new Error('expected settled');
    expect(s2.retainBatch).toBe(true);
    expect(resolveBatchToolbarTabs({ tracker: s2.nextBatch }).map((tab) => tab.state)).toEqual([
      'cancelled',
      'cancelled',
    ]);
  });

  it('extracts persisted thinking mode from report metadata and maps localized label keys', () => {
    const zh = createCollateI18n('zh-CN');
    const en = createCollateI18n('en');

    expect(reportThinkingMode({ metadata: { model: 'gpt-5.4', thinking: 'xhigh' } })).toBe('xhigh');
    expect(reportThinkingMode({ metadata: { model: 'deepseek-reasoner', thinking: 'enabled' } })).toBe(
      'enabled',
    );
    expect(reportThinkingMode({ metadata: { model: 'gpt-5.4' } })).toBeNull();
    expect(reportThinkingMode({ metadata: { model: 'gpt-5.4', thinking: 'invalid-level' } })).toBeNull();

    expect(zh.t(thinkingModeLabelKey('xhigh'))).toContain('超高');
    expect(en.t(thinkingModeLabelKey('xhigh'))).toContain('Extra High');
    expect(zh.t(thinkingModeLabelKey('disabled'))).toBe('关闭思考');
    expect(en.t(thinkingModeLabelKey('default'))).toBe('Model default');
  });

  it('clamps and steps DiffDrawer proportional width without fixed 960/1600 ceiling or dead zones', () => {
    // 大屏（可用区 2164px）允许一直拉满到 100%，无 1600px 硬上限
    const ultrawide = clampDiffDrawerRatio({ desiredPx: 2160, availablePx: 2164 });
    expect(ultrawide).toEqual({ ratio: 1, widthPx: 2164, boundary: 'max' });

    // 超出可用宽度时立刻夹紧为 1 且标记到达最大边界，不产生拖回死区
    const overflow = clampDiffDrawerRatio({ desiredPx: 2800, availablePx: 1400 });
    expect(overflow).toEqual({ ratio: 1, widthPx: 1400, boundary: 'max' });

    // 小于最小宽度 420px 时夹紧到底线并标记到达最小边界
    const underflow = clampDiffDrawerRatio({ desiredPx: 300, availablePx: 1000 });
    expect(underflow).toEqual({ ratio: 0.42, widthPx: 420, boundary: 'min' });

    // 窄窗口（可用区小于 420px）安全贴合可用区，不溢出窗口
    const tiny = clampDiffDrawerRatio({ desiredPx: 200, availablePx: 360 });
    expect(tiny).toEqual({ ratio: 1, widthPx: 360, boundary: 'max' });

    // 正常中间态按真实占比存储，随主窗口缩放同步伸缩
    const mid = clampDiffDrawerRatio({ desiredPx: 750, availablePx: 1000 });
    expect(mid).toEqual({ ratio: 0.75, widthPx: 750, boundary: 'none' });

    // 键盘微调按抽屉滑出方向保持直觉：右侧滑出时 ArrowLeft 变宽、ArrowRight 变窄
    const fromRightWider = stepDiffDrawerRatio({
      ratio: 0.7,
      availablePx: 1000,
      origin: 'right',
      key: 'ArrowLeft',
      stepPx: 50,
    });
    expect(fromRightWider).toBe(0.75);
    const fromRightNarrower = stepDiffDrawerRatio({
      ratio: 0.7,
      availablePx: 1000,
      origin: 'right',
      key: 'ArrowRight',
      stepPx: 50,
    });
    expect(fromRightNarrower).toBe(0.65);

    // 左侧滑出时 ArrowRight 变宽、ArrowLeft 变窄
    const fromLeftWider = stepDiffDrawerRatio({
      ratio: 0.7,
      availablePx: 1000,
      origin: 'left',
      key: 'ArrowRight',
      stepPx: 50,
    });
    expect(fromLeftWider).toBe(0.75);
  });

  it('maintains bounded LRU keep-alive ids for same-batch reports', () => {
    const allowed = new Set(['r1', 'r2', 'r3', 'r4']);
    let kept: string[] = [];
    kept = touchReportKeepAlive(kept, 'r1', allowed, 3);
    kept = touchReportKeepAlive(kept, 'r2', allowed, 3);
    kept = touchReportKeepAlive(kept, 'r3', allowed, 3);
    expect(kept).toEqual(['r1', 'r2', 'r3']);

    // 回到 r1 提升为最近访问，再进 r4 时淘汰最久未看的 r2
    kept = touchReportKeepAlive(kept, 'r1', allowed, 3);
    expect(kept).toEqual(['r2', 'r3', 'r1']);
    kept = touchReportKeepAlive(kept, 'r4', allowed, 3);
    expect(kept).toEqual(['r3', 'r1', 'r4']);

    // 重复命中当前末尾项时返回同一数组引用，避免不必要重渲染
    const sameRef = touchReportKeepAlive(kept, 'r4', allowed, 3);
    expect(sameRef).toBe(kept);

    // 切到另一批次或删除报告时自动裁剪不在 allowed 内的旧项
    expect(touchReportKeepAlive(kept, 'x1', new Set(['x1']), 3)).toEqual(['x1']);
    expect(touchReportKeepAlive(kept, null, null, 3)).toEqual([]);
  });

  it('resolves, clamps, and keyboard-steps bottom composer textarea height with scroll floor guard', () => {
    // 共享可用高度 = 300 + 76 = 376，扣除文件区保底 140 => 上限 236
    expect(resolveComposerMaxHeight({ scrollHeight: 300, textareaHeight: 76 })).toBe(236);
    // 极矮窗口下保底不低于最小输入框高度 68
    expect(resolveComposerMaxHeight({ scrollHeight: 80, textareaHeight: 76 })).toBe(COMPOSER_MIN_HEIGHT);
    expect(resolveComposerMaxHeight({ scrollHeight: Number.NaN, textareaHeight: 76 })).toBe(
      COMPOSER_MIN_HEIGHT,
    );

    // 边界判定：触底返回 min（切 n-resize），触顶返回 max（切 s-resize），中段返回 none（row-resize）
    expect(clampComposerHeight({ desiredPx: 50, maxPx: 260 })).toEqual({
      heightPx: COMPOSER_MIN_HEIGHT,
      boundary: 'min',
    });
    expect(clampComposerHeight({ desiredPx: 290, maxPx: 260 })).toEqual({
      heightPx: 260,
      boundary: 'max',
    });
    expect(clampComposerHeight({ desiredPx: 140.4, maxPx: 260 })).toEqual({
      heightPx: 140,
      boundary: 'none',
    });
    // 上下限重合（极矮窗口无法再拖动）时不给出误导性的单向边界光标
    expect(clampComposerHeight({ desiredPx: 100, maxPx: COMPOSER_MIN_HEIGHT })).toEqual({
      heightPx: COMPOSER_MIN_HEIGHT,
      boundary: 'none',
    });

    // 键盘微调：ArrowUp 增高（顶边上移）、ArrowDown 收缩（顶边下移）、Home/End 直达极值
    expect(
      stepComposerHeight({ currentPx: COMPOSER_DEFAULT_HEIGHT, maxPx: 240, key: 'ArrowUp', stepPx: 16 }),
    ).toBe(92);
    expect(
      stepComposerHeight({ currentPx: COMPOSER_DEFAULT_HEIGHT, maxPx: 240, key: 'ArrowDown', stepPx: 16 }),
    ).toBe(COMPOSER_MIN_HEIGHT);
    expect(stepComposerHeight({ currentPx: 150, maxPx: 240, key: 'Home' })).toBe(COMPOSER_MIN_HEIGHT);
    expect(stepComposerHeight({ currentPx: 150, maxPx: 240, key: 'End' })).toBe(240);
  });

  it('resolves Explorer nodes across single-repo, multi-repo, nested container, and non-git workspaces', () => {
    const mkRepo = (id: string, displayName: string, rootDisplayPath: string) => ({
      id,
      displayName,
      rootDisplayPath,
      commonDirectoryIdentity: id,
      objectFormat: 'sha1',
      unsupportedFeatures: [],
    });

    // 1. 单仓工作空间（工作空间根目录即仓库根）
    const single = [mkRepo('r1', 'collate', '/work/collate')];
    expect(findRepoAtWorkspaceDir('/work/collate', single, '', 'darwin')?.id).toBe('r1');
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work/collate',
        repositories: single,
        displayPath: 'src/App.tsx',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'r1', repoName: 'collate', path: 'src/App.tsx', kind: 'file' }]);

    // 2. 多仓工作空间：仓库根目录、仓内文件、包裹多仓的上级目录、仓外普通文件
    const multi = [
      mkRepo('r-api', 'api', '/work/services/api'),
      mkRepo('r-web', 'web', '/work/services/web'),
      mkRepo('r-docs', 'docs', '/work/docs'),
    ];
    expect(findRepoAtWorkspaceDir('/work', multi, 'services/api', 'darwin')?.id).toBe('r-api');
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: multi,
        displayPath: 'services/api',
        isDirectory: true,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'r-api', repoName: 'api', path: '', kind: 'repo' }]);
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: multi,
        displayPath: 'services/api/src/index.ts',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'r-api', repoName: 'api', path: 'src/index.ts', kind: 'file' }]);
    // 包裹多个子仓库的上级容器目录自动解析为全部子仓库。
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: multi,
        displayPath: 'services',
        isDirectory: true,
        platform: 'darwin',
      }),
    ).toEqual([
      { repoId: 'r-api', repoName: 'api', path: '', kind: 'repo' },
      { repoId: 'r-web', repoName: 'web', path: '', kind: 'repo' },
    ]);
    // 仓库外普通文件返回空数组（仍可只读预览，不参与 Git 审查范围）。
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: multi,
        displayPath: 'README.md',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([]);
  });

  it('merges, compacts, replaces, removes, and scores mixed file and directory review scopes', () => {
    const fileA = { repoId: 'r1', repoName: 'app', path: 'src/App.tsx', kind: 'file' as const };
    const fileB = {
      repoId: 'r1',
      repoName: 'app',
      path: 'src/components/Sidebar.tsx',
      kind: 'file' as const,
    };
    const dirComp = { repoId: 'r1', repoName: 'app', path: 'src/components', kind: 'dir' as const };
    const dirSrc = { repoId: 'r1', repoName: 'app', path: 'src', kind: 'dir' as const };
    const wholeR2 = { repoId: 'r2', repoName: 'core', path: '', kind: 'repo' as const };

    // 混合多选文件 + 文件夹：文件夹自动收敛掉其子文件。
    let scope = addScopeTargets([], [fileA, fileB, dirComp, wholeR2]);
    expect(scope).toEqual([
      {
        repoId: 'r1',
        repoName: 'app',
        paths: ['src/App.tsx', 'src/components'],
        pathKinds: { 'src/App.tsx': 'file', 'src/components': 'dir' },
      },
      { repoId: 'r2', repoName: 'core', paths: [], pathKinds: {} },
    ]);

    // 四态覆盖：精确选中、上级已含、部分包含、未选。
    expect(scopeCoverageForTargets(scope, [fileA])).toBe('exact');
    expect(scopeCoverageForTargets(scope, [fileB])).toBe('ancestor');
    expect(scopeCoverageForTargets(scope, [dirSrc])).toBe('partial');
    expect(scopeCoverageForTargets(scope, [wholeR2])).toBe('exact');
    expect(
      scopeCoverageForTargets(scope, [{ repoId: 'r2', repoName: 'core', path: 'src/lib.rs', kind: 'file' }]),
    ).toBe('ancestor');

    // 文件统计准确计入单文件（1）与目录文件数，不受目录表缺单文件条目影响。
    const tree = {
      totalFiles: 20,
      directories: [
        { path: 'src', fileCount: 15 },
        { path: 'src/components', fileCount: 6 },
      ],
    };
    expect(countSelectedDirectoryFiles(tree, scope[0].paths, scope[0].pathKinds)).toBe(7);
    expect(isDirectoryScopePath(tree, scope[0].pathKinds, 'src/App.tsx')).toBe(false);
    expect(isDirectoryScopePath(tree, scope[0].pathKinds, 'src/components')).toBe(true);

    // 移出 r1 的全部显式路径后应直接移出该仓库，绝不误扩大成全仓审查。
    scope = removeScopeTargets(scope, [fileA, dirComp]);
    expect(scope).toEqual([{ repoId: 'r2', repoName: 'core', paths: [], pathKinds: {} }]);

    // 替换范围。
    expect(replaceScopeTargets([fileA])).toEqual([
      { repoId: 'r1', repoName: 'app', paths: ['src/App.tsx'], pathKinds: { 'src/App.tsx': 'file' } },
    ]);
  });

  it('propagates Git status decorations to files and ancestor folders in Explorer', () => {
    const repos = [
      {
        id: 'r1',
        displayName: 'app',
        rootDisplayPath: '/ws/app',
        commonDirectoryIdentity: 'r1',
        objectFormat: 'sha1',
        unsupportedFeatures: [],
      },
    ];
    const statuses = {
      r1: {
        repoId: 'r1',
        revision: 1,
        coreSessionId: 's1',
        branchName: 'main',
        expected: { headOid: 'a', indexTreeOid: 'b', branchRef: 'refs/heads/main', fingerprint: 'f' },
        indexConflict: false,
        upstream: null,
        entries: [
          {
            pathKey: 'k1',
            displayPath: 'src/components/Button.tsx',
            oldPathKey: null,
            oldDisplayPath: null,
            indexStatus: '.',
            worktreeStatus: 'M',
            conflict: false,
            headMode: '100644',
            indexMode: '100644',
          },
          {
            pathKey: 'k2',
            displayPath: 'src/new.ts',
            oldPathKey: null,
            oldDisplayPath: null,
            indexStatus: '?',
            worktreeStatus: '?',
            conflict: false,
            headMode: '000000',
            indexMode: '000000',
          },
        ],
      },
    };
    const decos = buildExplorerGitDecorations('/ws', repos, statuses, 'darwin');
    expect(decos.files.get('app/src/components/Button.tsx')).toBe('modified');
    expect(decos.files.get('app/src/new.ts')).toBe('untracked');
    expect(decos.dirs.get('app/src/components')).toBe('modified');
    // modified 优先级高于 untracked。
    expect(decos.dirs.get('app/src')).toBe('modified');
    expect(decos.dirs.get('app')).toBe('modified');
  });

  it('handles win32 case-insensitive scope merging/coverage/removal, nested repo longest prefix, and whole-repo preservation', () => {
    const mkRepo = (id: string, displayName: string, rootDisplayPath: string) => ({
      id,
      displayName,
      rootDisplayPath,
      commonDirectoryIdentity: id,
      objectFormat: 'sha1',
      unsupportedFeatures: [],
    });

    // 1. 嵌套仓库/子模块命中“最长前缀”仓库，而非外层父仓库。
    const nested = [
      mkRepo('outer', 'outer', '/work/outer'),
      mkRepo('inner', 'inner', '/work/outer/vendor/inner'),
    ];
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: nested,
        displayPath: 'outer/vendor/inner/src/lib.rs',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'inner', repoName: 'inner', path: 'src/lib.rs', kind: 'file' }]);
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work',
        repositories: nested,
        displayPath: 'outer/src/main.rs',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'outer', repoName: 'outer', path: 'src/main.rs', kind: 'file' }]);

    // 2. Windows 路径解析、大小写折叠去重、父目录收敛、覆盖判定、计数与移出均保持一致且保留原始大小写。
    const winRepos = [mkRepo('r-win', 'App', 'C:\\Users\\Dev\\Work\\App')];
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '\\\\?\\c:\\users\\dev\\work',
        repositories: winRepos,
        displayPath: 'app\\Src\\App.tsx',
        isDirectory: false,
        platform: 'win32',
      }),
    ).toEqual([{ repoId: 'r-win', repoName: 'App', path: 'Src/App.tsx', kind: 'file' }]);

    const winFile1 = { repoId: 'r-win', repoName: 'App', path: 'Src/App.tsx', kind: 'file' as const };
    const winFile2 = { repoId: 'r-win', repoName: 'App', path: 'src/app.tsx', kind: 'file' as const };
    const winDir = { repoId: 'r-win', repoName: 'App', path: 'src', kind: 'dir' as const };

    let winScope = addScopeTargets([], [winFile1, winFile2], 'win32');
    // 同路径不同大小写只保留一条（保留首次原始大小写），计数不重复。
    expect(winScope[0].paths).toEqual(['Src/App.tsx']);
    expect(scopeCoverageForTargets(winScope, [winFile2], 'win32')).toBe('exact');
    expect(scopeCoverageForTargets(winScope, [winDir], 'win32')).toBe('partial');

    const winTree = { totalFiles: 12, directories: [{ path: 'Src', fileCount: 5 }] };
    expect(countSelectedDirectoryFiles(winTree, winScope[0].paths, winScope[0].pathKinds, 'win32')).toBe(1);
    expect(isDirectoryScopePath(winTree, winScope[0].pathKinds, 'src/app.tsx', 'win32')).toBe(false);

    // 用不同大小写的父目录合并时应收敛子文件，并用折叠键在目录表中命中 5 个文件。
    winScope = addScopeTargets(winScope, [winDir], 'win32');
    expect(winScope[0].paths).toEqual(['src']);
    expect(countSelectedDirectoryFiles(winTree, winScope[0].paths, winScope[0].pathKinds, 'win32')).toBe(5);
    expect(scopeCoverageForTargets(winScope, [winFile1], 'win32')).toBe('ancestor');

    // 不同大小写移出目录应清空该仓。
    expect(
      removeScopeTargets(winScope, [{ repoId: 'r-win', repoName: 'App', path: 'SRC', kind: 'dir' }], 'win32'),
    ).toEqual([]);

    // 3. 整仓 + 子目录合并不降级为子目录；整仓态下尝试移出单个子项保持整仓不变。
    const whole = addScopeTargets([], [{ repoId: 'r-win', repoName: 'App', path: '', kind: 'repo' }]);
    const mergedWhole = addScopeTargets(whole, [winDir, winFile1], 'win32');
    expect(mergedWhole).toEqual([{ repoId: 'r-win', repoName: 'App', paths: [], pathKinds: {} }]);
    const afterChildRemove = removeScopeTargets(mergedWhole, [winFile1], 'win32');
    expect(afterChildRemove).toEqual([{ repoId: 'r-win', repoName: 'App', paths: [], pathKinds: {} }]);
  });

  it('detects per-repository scope path overflow against the 200-path core limit', () => {
    expect(MAX_SCOPE_PATHS_PER_REPO).toBe(200);
    const atLimit = Array.from({ length: MAX_SCOPE_PATHS_PER_REPO }, (_, idx) => `src/f_${idx}.ts`);
    const within = [{ repoId: 'r1', repoName: 'app', paths: atLimit, pathKinds: {} }];
    expect(findScopeOverflowRepo(within)).toBeNull();

    const over = [
      { repoId: 'r1', repoName: 'app', paths: atLimit, pathKinds: {} },
      { repoId: 'r2', repoName: 'web', paths: [...atLimit, 'src/extra.ts'], pathKinds: {} },
    ];
    expect(findScopeOverflowRepo(over)?.repoId).toBe('r2');
    expect(findScopeOverflowRepo(over)?.repoName).toBe('web');
  });

  it('resolves non-Git workspace targets, hybrid folders, and workspace-only report titles', () => {
    const mkRepo = (id: string, displayName: string, rootDisplayPath: string) => ({
      id,
      displayName,
      rootDisplayPath,
      commonDirectoryIdentity: id,
      objectFormat: 'sha1',
      unsupportedFeatures: [],
    });

    // 1. 纯普通文件夹（无 Git 仓库）：根目录、子目录、单文件均解析为 targetKind='workspace'。
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work/plain',
        workspaceId: 'ws-plain',
        workspaceName: 'plain',
        gitAvailable: true,
        repositories: [],
        displayPath: '',
        isDirectory: true,
        platform: 'darwin',
      }),
    ).toEqual([{ repoId: 'ws-plain', repoName: 'plain', targetKind: 'workspace', path: '', kind: 'repo' }]);
    expect(
      resolveWorkspaceNodeTargets({
        workspaceRoot: '/work/plain',
        workspaceId: 'ws-plain',
        workspaceName: 'plain',
        gitAvailable: false,
        repositories: [mkRepo('r-stale', 'stale', '/work/plain')],
        displayPath: 'src/index.ts',
        isDirectory: false,
        platform: 'darwin',
      }),
    ).toEqual([
      { repoId: 'ws-plain', repoName: 'plain', targetKind: 'workspace', path: 'src/index.ts', kind: 'file' },
    ]);

    // 2. 混合工作区（Git 子仓 + 仓外普通目录）：仓内归属仓库，仓外归属工作空间目录目标。
    const repos = [mkRepo('r-api', 'api', '/work/space/api')];
    const apiTarget = resolveWorkspaceNodeTargets({
      workspaceRoot: '/work/space',
      workspaceId: 'ws-hybrid',
      workspaceName: 'space',
      gitAvailable: true,
      repositories: repos,
      displayPath: 'api/src/main.rs',
      isDirectory: false,
      platform: 'darwin',
    });
    const docsTarget = resolveWorkspaceNodeTargets({
      workspaceRoot: '/work/space',
      workspaceId: 'ws-hybrid',
      workspaceName: 'space',
      gitAvailable: true,
      repositories: repos,
      displayPath: 'docs/spec.md',
      isDirectory: false,
      platform: 'darwin',
    });
    expect(apiTarget).toEqual([{ repoId: 'r-api', repoName: 'api', path: 'src/main.rs', kind: 'file' }]);
    expect(docsTarget).toEqual([
      {
        repoId: 'ws-hybrid',
        repoName: 'space',
        targetKind: 'workspace',
        path: 'docs/spec.md',
        kind: 'file',
      },
    ]);

    const hybridScope = addScopeTargets([], [...apiTarget, ...docsTarget]);
    expect(hybridScope).toEqual([
      { repoId: 'r-api', repoName: 'api', paths: ['src/main.rs'], pathKinds: { 'src/main.rs': 'file' } },
      {
        repoId: 'ws-hybrid',
        repoName: 'space',
        targetKind: 'workspace',
        paths: ['docs/spec.md'],
        pathKinds: { 'docs/spec.md': 'file' },
      },
    ]);
    expect(scopeCoverageForTargets(hybridScope, docsTarget)).toBe('exact');

    // 3. 纯工作空间目录审查报告使用中性标题，Git 仓库审查报告保持原标题。
    const wsReport = {
      metadata: {
        reviewTarget: {
          kind: 'codebase',
          items: [
            {
              repoId: 'ws-plain',
              repoName: 'plain',
              targetKind: 'workspace',
              commitOid: null,
              commitSubject: null,
              fileCount: 3,
              source: 'working',
            },
          ],
        },
      },
    };
    const en = createCollateI18n('en');
    const zh = createCollateI18n('zh-CN');
    expect(reportTitle(wsReport)).toBe('代码审查报告');
    expect(reportTitle(wsReport, zh.t)).toBe('代码审查报告');
    expect(reportTitle(wsReport, en.t)).toBe('Code Review Report');
  });
});

describe('Agent integration UI helpers: working-tree/range targets, 4-tier severity counts, CLI workspaces', () => {
  it('never matches working-tree or range reports against staged index and formats titles cleanly', () => {
    const baseSnapshot: Snapshot = {
      id: 'snap-wt',
      repoId: 'repo-1',
      repositoryDisplayName: 'collate',
      headOid: 'abc123',
      indexTreeOid: 'tree123',
      branchRef: 'refs/heads/main',
      objectFormat: 'sha1',
      capturedAt: '2026-12-13T00:00:00Z',
      files: [],
      completeness: 'complete',
      limitations: [],
      targetKind: 'working-tree',
      commitOid: null,
      commitSubject: null,
      baseRef: null,
      mergeBaseOid: null,
    };
    const status: RepositoryStatus = {
      repoId: 'repo-1',
      revision: 1,
      coreSessionId: 'sess-1',
      branchName: 'main',
      indexConflict: false,
      expected: {
        headOid: 'abc123',
        indexTreeOid: 'tree123',
        branchRef: 'refs/heads/main',
        fingerprint: 'fp',
      },
      entries: [
        {
          pathKey: 'a.ts',
          displayPath: 'a.ts',
          oldPathKey: null,
          oldDisplayPath: null,
          indexStatus: 'M',
          worktreeStatus: '.',
          conflict: false,
          headMode: '100644',
          indexMode: '100644',
        },
      ],
      upstream: null,
    };

    const wtReport: Report = {
      id: 'rep-wt',
      reviewId: 'rev-wt',
      workspaceId: 'ws-1',
      createdAt: '2026-12-13T00:00:00Z',
      trigger: 'cli',
      coverage: { complete: true, provided: [], omitted: [], limitations: [] },
      rawMarkdown: '# Review',
      snapshots: [baseSnapshot],
      metadata: {
        severityCounts: { critical: 1, high: 2, medium: 0, low: 3 },
      },
    };
    expect(reportMatchesIndex(wtReport, [status])).toBe(false);
    expect(reportTitle(wtReport)).toBe('工作区变更审查报告');
    expect(reportSeverityCounts(wtReport)).toEqual({ critical: 1, high: 2, medium: 0, low: 3 });
    expect(reportSeverityCounts({ metadata: {} })).toBeNull();

    const rangeReport: Report = {
      ...wtReport,
      id: 'rep-range',
      snapshots: [{ ...baseSnapshot, id: 'snap-range', targetKind: 'range', baseRef: 'origin/main' }],
      metadata: {},
    };
    expect(reportMatchesIndex(rangeReport, [status])).toBe(false);
    expect(reportTitle(rangeReport)).toBe('分支范围审查报告');
    expect(reportTargetSummary(rangeReport)).toBe('collate (origin/main..HEAD)');
  });

  it('partitions user workspaces from CLI-origin workspaces while excluding forgotten ones', () => {
    const result = partitionWorkspaces([
      {
        id: 'ws-user',
        rootDisplayPath: '/repo-user',
        displayName: 'repo-user',
        availability: 'available',
        repositoryIds: ['r1'],
        createdAt: '2026-12-13T00:00:00Z',
        forgotten: false,
        origin: 'user',
      },
      {
        id: 'ws-cli',
        rootDisplayPath: '/repo-cli',
        displayName: 'repo-cli',
        availability: 'available',
        repositoryIds: ['r2'],
        createdAt: '2026-12-13T00:00:00Z',
        forgotten: false,
        origin: 'cli',
      },
      {
        id: 'ws-gone',
        rootDisplayPath: '/repo-gone',
        displayName: 'repo-gone',
        availability: 'available',
        repositoryIds: [],
        createdAt: '2026-12-13T00:00:00Z',
        forgotten: true,
        origin: 'cli',
      },
    ]);
    expect(result.userWorkspaces.map((w) => w.id)).toEqual(['ws-user']);
    expect(result.cliWorkspaces.map((w) => w.id)).toEqual(['ws-cli']);
  });

  it('settles multi-model batch when zero-vuln deduplication completes sibling tasks without reportId', () => {
    const tA: Task = {
      taskId: 't-zero-a',
      workspaceId: 'ws-1',
      batchId: 'batch-zero',
      profileId: 'p-1',
      model: 'model-a',
      state: 'running',
    };
    const tB: Task = {
      taskId: 't-zero-b',
      workspaceId: 'ws-1',
      batchId: 'batch-zero',
      profileId: 'p-2',
      model: 'model-b',
      state: 'running',
    };

    const doneA: Task = { ...tA, state: 'completed', reportId: 'rep-shared-0vuln' };
    const doneB: Task = {
      ...tB,
      state: 'completed',
      reportId: null,
      sharedReportId: 'rep-shared-0vuln',
    };

    // Both the archiving task and the deduplicated reportless sibling must be consumed.
    const consumed = consumeSettledSessionTasks(new Set(['t-zero-a', 't-zero-b']), [doneA, doneB]);
    expect(consumed.settled.map((t) => [t.taskId, t.state, t.reportId, t.sharedReportId])).toEqual([
      ['t-zero-a', 'completed', 'rep-shared-0vuln', undefined],
      ['t-zero-b', 'completed', null, 'rep-shared-0vuln'],
    ]);
    expect(consumed.nextPending.size).toBe(0);

    // Refreshing from SQLite without `sharedReportId` must preserve the group-scoped link.
    const refreshedB = mergeTaskPreservingBatchMeta(
      doneB,
      { ...tB, state: 'completed', reportId: null },
      'batch-zero',
    );
    expect(refreshedB.sharedReportId).toBe('rep-shared-0vuln');

    // Batch tracker must transition to `settled` and open the shared archived report even if focused on tB.
    const tracker = createSessionBatchTracker('batch-zero', 'ws-1', [tA, tB]);
    const step1 = settleSessionBatchTask({
      batch: tracker,
      item: doneA,
      workspaceTasks: [doneA, tB],
      focusedTaskId: 't-zero-b',
    });
    expect(step1.kind).toBe('running');

    const step2 = settleSessionBatchTask({
      batch: step1.nextBatch,
      item: doneB,
      workspaceTasks: [doneA, doneB],
      focusedTaskId: 't-zero-b',
    });
    expect(step2.kind).toBe('settled');
    if (step2.kind === 'settled') {
      expect(step2.targetReportId).toBe('rep-shared-0vuln');
      expect(step2.completedCount).toBe(1);
      expect(step2.incompleteTasks).toEqual([]);
      expect(step2.retainBatch).toBe(false);
    }

    // Deleting the shared report must clear `sharedReportId` on deduplicated siblings as well.
    const pruned = pruneDeletedBatchReports({ 'batch-zero': step2.nextBatch }, new Set(['rep-shared-0vuln']));
    expect(pruned['batch-zero']?.tasksById['t-zero-a']?.reportId).toBeNull();
    expect(pruned['batch-zero']?.tasksById['t-zero-b']?.sharedReportId).toBeNull();

    // Updating only `sharedReportId` in syncBatchTrackerTasks must produce a new tracker snapshot.
    const baseCompleted = syncBatchTrackerTasks(tracker, [{ ...tB, state: 'completed', reportId: null }]);
    const withSharedId = syncBatchTrackerTasks(baseCompleted, [doneB]);
    expect(withSharedId).not.toBe(baseCompleted);
    expect(withSharedId.tasksById['t-zero-b']?.sharedReportId).toBe('rep-shared-0vuln');
    // Re-syncing without `sharedReportId` preserves the link without spurious tracker replacement.
    const withoutSharedField = syncBatchTrackerTasks(withSharedId, [
      { ...tB, state: 'completed', reportId: null },
    ]);
    expect(withoutSharedField).toBe(withSharedId);
  });
});
