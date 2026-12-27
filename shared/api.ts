import type { ResolvedLocale } from './i18n';
import type { IpcMethod } from './methods';
import type {
  AccentTheme,
  AppEvent,
  Capabilities,
  CliInstallStatus,
  CodebaseTargetKind,
  ColorTheme,
  CommitDetail,
  Content,
  Diff,
  Discovery,
  FileNode,
  GitOperation,
  HistoryPage,
  MarketplaceCatalogResponse,
  MarketplaceListMode,
  MessageDraft,
  Profile,
  ProfileAuthMode,
  ProfileConfig,
  ProfileTestResult,
  RemoteModelInfo,
  Report,
  ReportSummary,
  ReportTrigger,
  Repository,
  RepositoryStatus,
  RepositoryTree,
  ResetPlan,
  Result,
  Rule,
  RuleContent,
  Skill,
  SnapshotFile,
  SoundCue,
  StorageGcStats,
  Task,
  TrustedRepositoryRecord,
  WindowBootMode,
  Workspace,
  WorkspaceActivationResult,
} from './types';

type EmptyParams = Record<string, never>;
type RepoParams = { repoId: string };
type WorkspaceParams = { workspaceId: string };
type StageTarget = { pathKey: string; oldPathKey?: string };
type OpParams = { repoId: string; operationId: string };
type CodebaseTarget = {
  repoId: string;
  source: 'working' | 'head';
  targetKind?: CodebaseTargetKind;
  paths?: string[];
};
type ReviewTarget = { repoId: string } | { repoId: string; commitOid: string } | CodebaseTarget;
type SettingKey = 'shell' | 'workspaceUi' | 'consistencyMode' | 'exclusions';

export interface ParamsMap {
  'app.capabilities': EmptyParams;
  'app.keepOpen': EmptyParams;
  'app.flushComplete': { id: string; ok: boolean };
  'app.copy': { text: string };
  'app.openExternal': { url: string };
  'app.checkUpdates': EmptyParams;
  'app.previewSound': { cue: SoundCue };
  'window.minimize': EmptyParams;
  'window.toggleMaximize': EmptyParams;
  'window.close': EmptyParams;
  'window.state': EmptyParams;
  'workspace.open': EmptyParams;
  'workspace.activate': { workspaceId: string | null };
  'workspace.opened': EmptyParams;
  'workspace.list': EmptyParams;
  'workspace.forget': WorkspaceParams;
  'workspace.pin': WorkspaceParams;
  'workspace.setTrust': WorkspaceParams & { trusted: boolean };
  'workspace.reveal': WorkspaceParams;
  'trust.list': EmptyParams;
  'cli.status': EmptyParams;
  'cli.install': EmptyParams;
  'cli.uninstall': EmptyParams;
  'repository.list': WorkspaceParams;
  'repository.discover': WorkspaceParams;
  'repository.tree': RepoParams & { source: 'working' | 'head'; targetKind?: CodebaseTargetKind };
  'files.list': WorkspaceParams & { pathKey?: string; showIgnored: boolean };
  'files.search': WorkspaceParams & { query: string; showIgnored: boolean; limit?: number };
  'files.read': WorkspaceParams & { pathKey: string };
  'git.status': RepoParams;
  'git.configure': { mode: 'choose' | 'auto' | 'recheck' };
  'git.stage': OpParams & { files: StageTarget[] };
  'git.unstage': OpParams & { files: StageTarget[] };
  'git.diff': RepoParams & {
    pathKey: string;
    oldPathKey?: string;
    group: 'index' | 'worktree' | 'untracked';
  };
  'git.history': RepoParams & {
    scope: 'current' | 'all';
    cursor?: string | null;
    generation: number;
  };
  'git.commitFiles': RepoParams & { commitOid: string };
  'git.commitDetail': RepoParams & { commitOid: string };
  'git.commitDiff': RepoParams & { commitOid: string; pathKey: string };
  'git.fetch': OpParams;
  'git.pull': OpParams & { strategy?: 'ff-only' | 'merge' | 'rebase' };
  'git.push': OpParams & { retryOperationId?: string };
  'git.prepareReset': RepoParams & { mode: 'soft' | 'hard' };
  'git.reset': OpParams & {
    mode: 'soft' | 'hard';
    expectedHeadOid: string;
    /** 一次性重置计划 ID；绑定分支、HEAD、目标父提交、索引树与待丢弃内容标识。 */
    planId?: string;
    /** 无 planId 时可选绑定的期望分支引用（detached HEAD 传 null）。 */
    expectedBranchRef?: string | null;
    /** Hard Reset 在存在已跟踪未提交改动时必须显式确认。 */
    confirmDiscard?: boolean;
    /** 确认时展示的待丢弃文件数；实际更多时后端按未确认处理。 */
    confirmDiscardCount?: number;
  };
  'snapshot.diff': { snapshotId: string; pathKey: string };
  'reviews.start': WorkspaceParams & {
    repositories: ReviewTarget[];
    intent: string;
    profileId: string;
    model?: string;
    skillId?: string;
    batchId?: string;
    snapshotIds?: string[];
  };
  'reviews.startBatch': WorkspaceParams & {
    repositories: ReviewTarget[];
    intent: string;
    targets: { profileId: string; model?: string }[];
    skillId?: string;
  };
  'reviews.resume': { taskId: string };
  'reviews.skip': WorkspaceParams & { repositories: RepoParams[] };
  'reviews.tasks': WorkspaceParams;
  'reviews.cancel': { taskId: string };
  'reports.list': {
    workspaceId?: string;
    cursor?: string | null;
    includeHook?: boolean;
    trigger?: ReportTrigger;
    limit?: number;
  };
  'reports.get': { reportId: string };
  'reports.readFile': { reportId: string; repoId: string; path: string };
  'reports.delete': { reportId: string };
  'reports.deleteBatch': { reportIds: string[] };
  'reports.export': { reportId: string };
  'storage.gc': EmptyParams;
  'diagrams.repair': {
    profileId: string;
    model?: string;
    source: string;
    error?: string;
  };
  'messages.getDraft': RepoParams;
  'messages.save': RepoParams & {
    workspaceId: string;
    text: string;
    expectedEditVersion: number;
  };
  'messages.generate': RepoParams & {
    workspaceId: string;
    profileId: string;
    model?: string;
    expectedEditVersion: number;
    requestId?: string;
  };
  'messages.cancel': { requestId: string };
  'rules.get': { repoId: string | null; kind: 'message' | 'review' };
  'rules.save': {
    repoId: string | null;
    kind: 'message' | 'review';
    expectedVersion: number;
    content: Record<string, unknown>;
  };
  'rules.reset': RepoParams & {
    kind: 'message' | 'review';
    expectedVersion: number;
  };
  'rules.infer': RepoParams & {
    profileId: string;
    model?: string;
    limit: number;
  };
  'profiles.list': EmptyParams;
  'profiles.save': {
    id?: string;
    name: string;
    config: ProfileConfig;
    apiKey?: string;
    confirmOriginChange?: boolean;
  };
  'profiles.disable': { id: string };
  'profiles.test': {
    id: string;
    capability: 'generation' | 'tools' | 'all';
    model?: string;
  };
  'profiles.fetchModels': {
    id?: string;
    baseUrl: string;
    apiKey?: string;
    authMode?: ProfileAuthMode;
    envVar?: string;
  };
  'commits.submit': WorkspaceParams & {
    repositories: { repoId: string; draftVersion: number }[];
    push: boolean;
  };
  'operations.list': { repoId?: string };
  'operations.inspect': { operationId: string };
  'operations.reconcile': { operationId: string };
  'settings.get': { key: SettingKey };
  'settings.set': { key: SettingKey; value: unknown };
  'skills.list': EmptyParams;
  'skills.marketplaceList': { mode?: MarketplaceListMode };
  'skills.marketplaceInstall': { itemId: string };
  'skills.import': {
    source: 'folder' | 'zip' | 'git';
    url?: string;
    subpath?: string;
  };
  'skills.create': {
    name: string;
    description: string;
    content: string;
  };
  'skills.read': { skillId: string };
  'skills.update': {
    skillId: string;
    name?: string;
    description?: string;
    content?: string;
    resetMeta?: boolean;
  };
  'skills.pull': { skillId: string };
  'skills.remove': { skillId: string };
  'skills.toggle': { skillId: string; enabled: boolean };
}

export type Method = IpcMethod;

export interface Outputs {
  'app.capabilities': Capabilities;
  'app.keepOpen': null;
  'app.flushComplete': null;
  'app.copy': null;
  'app.openExternal': null;
  'app.checkUpdates': {
    state: 'unconfigured' | 'current' | 'available';
    version?: string;
    url?: string;
    notes?: string;
  };
  'app.previewSound': null;
  'window.minimize': null;
  'window.toggleMaximize': boolean;
  'window.close': null;
  'window.state': { maximized: boolean; fullScreen: boolean };
  'workspace.open': {
    workspaceId: string;
    discovery: Discovery | null;
    error: unknown;
    focusedExisting?: boolean;
    closedCurrentWindow?: boolean;
  } | null;
  'workspace.activate': WorkspaceActivationResult;
  'workspace.opened': Record<string, string>;
  'workspace.list': Workspace[];
  'workspace.forget': null;
  'workspace.pin': null;
  'workspace.setTrust': { trusted: boolean; repoCount: number };
  'workspace.reveal': null;
  'trust.list': TrustedRepositoryRecord[];
  'cli.status': CliInstallStatus;
  'cli.install': CliInstallStatus;
  'cli.uninstall': CliInstallStatus;
  'repository.list': Repository[];
  'repository.discover': Discovery;
  'repository.tree': RepositoryTree;
  'files.list': FileNode[];
  'files.search': { items: FileNode[]; truncated: boolean };
  'files.read': Content;
  'git.status': RepositoryStatus;
  'git.configure': Capabilities;
  'git.stage': GitOperation;
  'git.unstage': GitOperation;
  'git.diff': Diff;
  'git.history': HistoryPage;
  'git.commitFiles': SnapshotFile[];
  'git.commitDetail': CommitDetail;
  'git.commitDiff': Diff;
  'git.fetch': GitOperation;
  'git.pull': GitOperation;
  'git.push': GitOperation;
  'git.prepareReset': ResetPlan;
  'git.reset': GitOperation;
  'snapshot.diff': Diff;
  'reviews.start': Task;
  'reviews.startBatch': Task[];
  'reviews.resume': Task;
  'reviews.skip': { id: string; kind: string };
  'reviews.tasks': Task[];
  'reviews.cancel': null;
  'reports.list': { items: ReportSummary[]; nextCursor: string | null };
  'reports.get': Report;
  'reports.readFile': Content;
  'reports.delete': null;
  'reports.deleteBatch': { deleted: number };
  'reports.export': boolean;
  'storage.gc': StorageGcStats;
  'diagrams.repair': { source: string };
  'messages.getDraft': MessageDraft | null;
  'messages.save': MessageDraft;
  'messages.generate': {
    candidate: string;
    runId: string;
    snapshotId: string;
    expectedEditVersion: number;
    ruleVersionId: string;
  };
  'messages.cancel': boolean;
  'rules.get': Rule;
  'rules.save': Rule;
  'rules.reset': null;
  'rules.infer': {
    content: RuleContent;
    sampleOids: string[];
    actualCount: number;
    runId: string;
  };
  'profiles.list': Profile[];
  'profiles.save': { id: string };
  'profiles.disable': null;
  'profiles.test': ProfileTestResult;
  'profiles.fetchModels': RemoteModelInfo[];
  'commits.submit': GitOperation[];
  'operations.list': GitOperation[];
  'operations.inspect': GitOperation;
  'operations.reconcile': { operation: GitOperation; facts: Record<string, unknown> };
  'settings.get': unknown;
  'settings.set': null;
  'skills.list': Skill[];
  'skills.marketplaceList': MarketplaceCatalogResponse;
  'skills.marketplaceInstall': Skill;
  'skills.import': Skill;
  'skills.create': Skill;
  'skills.read': { skill: Skill; content: string };
  'skills.update': Skill;
  'skills.pull': Skill;
  'skills.remove': null;
  'skills.toggle': Skill;
}

// 静态校验 ParamsMap 与 Outputs 与 IPC_METHODS 键集合完全对齐。
type _AssertExact<A, B> = [A] extends [B] ? ([B] extends [A] ? true : never) : never;
const _contractCheck: [_AssertExact<keyof ParamsMap, Method>, _AssertExact<keyof Outputs, Method>] = [
  true,
  true,
];
void _contractCheck;

export type Invoke = <K extends Method>(method: K, params: ParamsMap[K]) => Promise<Result<Outputs[K]>>;
type Namespaces = Method extends `${infer Namespace}.${string}` ? Namespace : never;
export type CollateApi = {
  [N in Namespaces]: {
    [K in Method as K extends `${N}.${infer Action}` ? Action : never]: (
      params: ParamsMap[K],
    ) => Promise<Result<Outputs[K]>>;
  };
} & {
  onEvent: (fn: (event: AppEvent) => void) => () => void;
  platform: string;
  initialLocale: ResolvedLocale;
  systemLocale: ResolvedLocale;
  initialTheme?: ColorTheme;
  initialAccent?: AccentTheme;
  windowLabel?: string;
  initialMode?: WindowBootMode;
  initialWorkspaceId?: string | null;
};

declare global {
  interface Window {
    collate: CollateApi;
  }
}
