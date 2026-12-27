export type { AppError } from './generated/AppError';
export type { AiLanguagePreference, LocalePreference, ResolvedLocale } from './i18n';
export type { Workspace } from './generated/Workspace';
export type { Repository } from './generated/Repository';
export type { ExpectedState } from './generated/ExpectedState';
export type { RepositoryStatus } from './generated/RepositoryStatus';
export type { ChangeEntry } from './generated/ChangeEntry';
export type { Content } from './generated/Content';
export type { SnapshotFile } from './generated/SnapshotFile';
export type { Snapshot } from './generated/Snapshot';
export type { Diff } from './generated/Diff';
export type { HistoryCommit } from './generated/HistoryCommit';
export type { CommitDetail } from './generated/CommitDetail';
export type { HistoryPage } from './generated/HistoryPage';
export type { FileNode } from './generated/FileNode';
export type { MessageDraft } from './generated/MessageDraft';
export type { Rule } from './generated/Rule';
export type { DirectoryEntry } from './generated/DirectoryEntry';
export type { RepositoryTree } from './generated/RepositoryTree';
export type { GitOperation } from './generated/GitOperation';
import type { AppError } from './generated/AppError';
import type { Snapshot } from './generated/Snapshot';
export type Result<T> = { ok: true; result: T } | { ok: false; error: AppError };
export type ColorTheme = 'light' | 'dark';
export type AccentTheme = 'copper' | 'cyan' | 'cobalt' | 'macaron' | 'pixel-lemon';
export type SoundCue = 'complete' | 'failed';
export type Phase = 'staging' | 'review' | 'commit';
export type ProfileAuthMode = 'stored' | 'env' | 'none';
export type ProfileKeyStatus = 'ok' | 'none' | 'missing' | 'corrupt' | 'legacy';
export type ThinkingMode = 'default' | 'enabled' | 'disabled' | 'low' | 'medium' | 'high' | 'xhigh' | 'max';
export type ModelContextSource = 'remote' | 'custom';
export interface ModelSettings {
  contextTokens?: number;
  contextSource?: ModelContextSource;
  maxOutputTokens?: number;
  thinking?: ThinkingMode;
  toolsEnabled?: boolean;
  maxConcurrency?: number;
}
export interface ProfileConfig {
  baseUrl: string;
  model: string;
  models?: string[];
  modelSettings?: Record<string, ModelSettings>;
  presetId?: string;
  provider: 'deepseek' | 'glm' | 'compatible';
  authMode?: ProfileAuthMode;
  envVar?: string;
  maxOutputTokens: number;
  maxInputBytes: number;
  maxToolCalls: number;
  maxConcurrency?: number;
  timeoutSeconds: number;
  exclusions: string[];
  thinking: ThinkingMode;
}
export interface RemoteModelInfo {
  id: string;
  contextTokens?: number;
}
export interface ProfileTestResult {
  ok: boolean;
  capability: string;
  toolsSupported?: boolean;
  detail?: string;
}
export interface Profile {
  id: string;
  name: string;
  config: ProfileConfig;
  version: number;
  hasKey: boolean;
  keyHint?: string;
  keyStatus?: ProfileKeyStatus;
  envReady?: boolean;
}
export interface Coverage {
  complete: boolean;
  provided: { snapshotId: string; pathKey: string }[];
  omitted: { snapshotId: string; pathKey: string; reason: string }[];
  limitations: string[];
}
export type CodebaseTargetKind = 'repository' | 'workspace';
export interface ReportTargetItem {
  repoId: string;
  repoName: string;
  targetKind?: CodebaseTargetKind | null;
  commitOid: string | null;
  commitSubject: string | null;
  baseRef?: string | null;
  mergeBaseOid?: string | null;
  fileCount: number;
  source?: 'working' | 'head';
  paths?: string[];
}
export type ReportTargetKind = 'staged' | 'commit' | 'codebase' | 'working-tree' | 'range';
export interface ReportTargetMeta {
  kind: ReportTargetKind;
  items: ReportTargetItem[];
}
export type ReportTrigger = 'desktop' | 'cli' | 'mcp' | 'hook';
export interface SeverityCounts {
  critical: number;
  high: number;
  medium: number;
  low: number;
}
export interface TrustedRepositoryRecord {
  commonDirIdentity: string;
  displayPath: string;
  source: string;
  createdAt: string;
}
export interface CliHostIntegrationSummary {
  claudeCode: boolean;
  cursor: boolean;
  codex: boolean;
}
export interface CliInstallStatus {
  installed: boolean;
  installState?: 'installed' | 'not_installed' | 'conflict';
  bundledAvailable: boolean;
  bundledPath: string | null;
  installPath: string;
  inPath: boolean;
  pathEntry: string;
  version: string;
  platform: string;
  hosts: CliHostIntegrationSummary;
}
export interface ReportReadFile {
  repoId: string;
  repoName: string;
  path: string;
}
export interface CommitReviewSelection {
  repoId: string;
  repoName: string;
  commitOid: string;
  subject: string;
  author: string;
  time: string;
}
export interface CodebaseReviewSelection {
  repoId: string;
  repoName: string;
  targetKind?: CodebaseTargetKind;
  paths: string[];
  /** 记录已选路径的类型（文件或目录），用于准确统计文件数与展示标签图标。 */
  pathKinds?: Record<string, 'file' | 'dir'>;
}
export interface ModelSelection {
  profileId: string;
  model: string;
}
export interface BatchReportRef {
  id: string;
  model: string;
  profileId?: string;
  createdAt: string;
}
export interface ReportSummary {
  id: string;
  reviewId: string;
  workspaceId: string;
  createdAt: string;
  trigger?: ReportTrigger;
  coverage: Coverage;
  metadata?: Record<string, unknown>;
}
export interface Report extends ReportSummary {
  rawMarkdown: string;
  snapshots: Snapshot[];
  metadata: Record<string, unknown>;
  batchReports?: BatchReportRef[];
}
export interface StorageGcStats {
  snapshots: number;
  blobs: number;
  bytes: number;
  operations: number;
  runs: number;
  plans: number;
  drafts: number;
  decisions: number;
  sessions: number;
  hookReports?: number;
}
export interface ReviewOrchestrationState {
  mode: 'multi';
  startedAt: number;
  updatedAt: number;
  phases: AgentPhase[];
  lanes: AgentLane[];
  tools: AgentToolEvent[];
}
export interface ReportOrchestrationLaneMeta {
  id: string;
  name: string;
  role: string;
  kind: 'lead' | 'sub';
  status: LaneStatus;
  filesCount: number;
  findings?: number;
  durationMs?: number;
  summary?: string;
}
export interface ReportOrchestrationMeta {
  mode: 'multi';
  strategySummary?: string;
  durationMs: number;
  specialistCount: number;
  candidateFindings?: number;
  confirmedFindings?: number;
  uncertainFindings?: number;
  filteredFindings?: number;
  lanes: ReportOrchestrationLaneMeta[];
  rejectedFindings?: { title: string; reason: string; confidence?: number }[];
}
export interface Task {
  taskId: string;
  workspaceId: string;
  state: string;
  batchId?: string | null;
  profileId?: string;
  model?: string;
  version?: number;
  reportId?: string | null;
  sharedReportId?: string | null;
  reviewId?: string;
  preview?: string;
  progress?: string;
  error?: AppError | null;
  snapshotIds?: string[];
  usage?: Record<string, unknown>;
  toolCalls?: number;
  elapsedMs?: number;
  resumable?: boolean;
  external?: boolean;
  orchestration?: ReviewOrchestrationState;
}
export type SkillSource = 'folder' | 'zip' | 'git' | 'builtin' | 'custom';
export type SkillEngine = 'native';
export const SKILL_CAP_IDS = ['readonly', 'subagent', 'bash', 'write', 'interactive', 'sandbox'] as const;
export type SkillCapId = (typeof SKILL_CAP_IDS)[number];

const LEGACY_SKILL_CAP_MAP: Record<string, SkillCapId> = {
  readonly: 'readonly',
  只读工具: 'readonly',
  subagent: 'subagent',
  子代理: 'subagent',
  bash: 'bash',
  Bash: 'bash',
  write: 'write',
  写文件: 'write',
  interactive: 'interactive',
  交互提问: 'interactive',
  sandbox: 'sandbox',
  沙箱: 'sandbox',
};

/** 将技能能力标签归一化为稳定的英文枚举 ID（兼容旧版 skills.json 写入的中文标签）。 */
export function normalizeSkillCap(raw: string): SkillCapId | null {
  return LEGACY_SKILL_CAP_MAP[raw] ?? null;
}
export interface SkillDependencyCheck {
  compatibility?: string;
  hasScripts: boolean;
  manifestFiles: string[];
  detectedTools: { name: string; available: boolean }[];
}
export interface Skill {
  id: string;
  name: string;
  slug?: string;
  description: string;
  source: SkillSource;
  engine: SkillEngine;
  enabled: boolean;
  caps: string[];
  origin?: string;
  gitUrl?: string;
  gitRef?: string;
  subpath?: string;
  commitSha?: string;
  fullCommitSha?: string;
  pinnedCommitSha?: string;
  catalogId?: string;
  catalogTier?: MarketplaceTier;
  catalogVersion?: string;
  customName?: boolean;
  customDescription?: boolean;
  dependencies?: SkillDependencyCheck;
  updatedAt: string;
}

export type MarketplaceTier = 'official' | 'community';

export type MarketplaceWarningCode = 'offline' | 'fetch_failed' | 'invalid_remote' | 'schema_unsupported';

export type MarketplaceListMode = 'cached' | 'auto' | 'refresh';

export interface LocalizedText {
  'zh-CN'?: string;
  en?: string;
  [locale: string]: string | undefined;
}

export interface MarketplaceSkillItem {
  id: string;
  tier: MarketplaceTier;
  version?: string;
  name: LocalizedText;
  description: LocalizedText;
  author: string;
  license: string;
  tags: string[];
  gitUrl: string;
  gitRef: string;
  commitSha?: string;
  subpath?: string;
  homepage?: string;
  caps: string[];
  requires: string[];
  minAppVersion?: string;
}

export interface MarketplaceCatalogResponse {
  items: MarketplaceSkillItem[];
  source: 'remote' | 'cache' | 'snapshot';
  updatedAt: string;
  fetchedAt?: string;
  stale: boolean;
  warningCode?: MarketplaceWarningCode;
}
export type LaneStatus = 'idle' | 'running' | 'done' | 'failed';
export interface AgentLane {
  id: string;
  name: string;
  role: string;
  kind: 'lead' | 'sub';
  status: LaneStatus;
  detail?: string;
  files: string[];
  findings?: number;
  result?: string;
  startedAt?: number;
  endedAt?: number;
}
export interface AgentToolEvent {
  id: string;
  laneId: string;
  kind: string;
  title: string;
  status: string;
  command?: string;
  locations?: string[];
  at: number;
}
export interface AgentPhase {
  label: string;
  status: 'pending' | 'in_progress' | 'completed';
}
export interface MessageStreamEvent {
  requestId: string;
  repoId: string;
  workspaceId?: string;
  phase: 'preparing' | 'streaming' | 'done' | 'cancelled' | 'error';
  text: string;
}
export interface WorkspaceActivationResult {
  workspaceId: string | null;
  focusedExisting: boolean;
  closedCurrentWindow: boolean;
}
export type WindowBootMode = 'restore' | 'empty';
interface AppEventMeta {
  seq: number;
  sessionId: string;
}
export type AppEvent =
  | (AppEventMeta & {
      topic: 'review.updated';
      workspaceId?: string;
      task: Task;
    })
  | (AppEventMeta & {
      topic: 'message.stream';
      workspaceId?: string;
      messageStream: MessageStreamEvent;
    })
  | (AppEventMeta & {
      topic: 'repository.invalidated';
      workspaceId?: string;
    })
  | (AppEventMeta & {
      topic: 'app.closing';
      closing: boolean;
      error?: AppError;
    })
  | (AppEventMeta & {
      topic: 'app.flushDrafts';
      requestId: string;
    })
  | (AppEventMeta & {
      topic: 'window.state';
      maximized: boolean;
      fullScreen: boolean;
    })
  | (AppEventMeta & {
      topic: 'settings.changed';
      key: 'shell' | 'exclusions' | 'consistencyMode' | 'capabilities';
      value: unknown;
    })
  | (AppEventMeta & {
      topic: 'profiles.changed';
    })
  | (AppEventMeta & {
      topic: 'skills.changed';
    })
  | (AppEventMeta & {
      topic: 'workspaces.changed';
    })
  | (AppEventMeta & {
      topic: 'windows.workspacesChanged';
      opened: Record<string, string>;
    });
export interface Capabilities {
  git: { path: string; version: string } | null;
  gitError: AppError | null;
  platform: string;
  version: string;
}
export interface Discovery {
  repositoryIds: string[];
  complete: boolean;
  limitations: string[];
  directoriesScanned: number;
}
export interface ResetPlan {
  planId: string;
  repoId: string;
  mode: 'soft' | 'hard';
  branchName: string;
  branchRef: string | null;
  headOid: string;
  targetOid: string;
  indexTreeOid: string | null;
  discardPaths: string[];
  untrackedConflicts: string[];
}
export interface RuleContent {
  prompt: string;
}
export type PreviewTarget = { origin?: 'left' | 'right' } & (
  | {
      kind: 'change';
      repoId: string;
      pathKey: string;
      oldPathKey?: string;
      group: 'index' | 'worktree' | 'untracked';
      title: string;
      position: 'drawer';
    }
  | { kind: 'working'; workspaceId: string; pathKey: string; title: string; position: 'drawer' }
  | { kind: 'commit'; repoId: string; commitOid: string; pathKey: string; title: string; position: 'drawer' }
  | {
      kind: 'snapshot';
      snapshotId: string;
      pathKey: string;
      line?: number;
      endLine?: number;
      jumpNonce?: number;
      title: string;
      position: 'drawer';
    }
  | {
      kind: 'reportFile';
      reportId: string;
      repoId: string;
      path: string;
      line?: number;
      endLine?: number;
      anchors?: string[];
      jumpNonce?: number;
      title: string;
      position: 'drawer';
    }
  | { kind: 'report'; reportId: string; title: string; position: 'drawer' }
);
