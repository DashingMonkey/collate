-- Collate 数据库基线结构（最新版本，对应 SCHEMA_VERSION）。
-- 新库直接执行本文件；已有库由 Store::open 按 PRAGMA user_version 增量迁移。
-- 结构调整时：同时改本文件与 core/src/store.rs 的 migrate()，并提升 SCHEMA_VERSION。
-- 需要 SQLite JSON 函数；外键、WAL 与同步等级由 Store::open 在建连接时设置，本文件不重复声明。

CREATE TABLE app_settings (
  key TEXT PRIMARY KEY,
  value_json TEXT NOT NULL CHECK(json_valid(value_json)),
  version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
  updated_at TEXT NOT NULL
);
CREATE TABLE workspaces (
  id TEXT PRIMARY KEY,
  display_name TEXT NOT NULL,
  root_display_path TEXT NOT NULL,
  root_path_bytes BLOB NOT NULL,
  root_identity TEXT NOT NULL UNIQUE,
  availability TEXT NOT NULL DEFAULT 'available'
    CHECK(availability IN ('available','missing','denied')),
  origin TEXT NOT NULL DEFAULT 'user' CHECK(origin IN ('user','cli')),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  forgotten_at TEXT
);
CREATE TABLE repositories (
  id TEXT PRIMARY KEY,
  display_name TEXT NOT NULL,
  root_display_path TEXT NOT NULL,
  root_path_bytes BLOB NOT NULL,
  worktree_identity TEXT NOT NULL UNIQUE,
  git_dir_bytes BLOB NOT NULL,
  common_dir_identity TEXT NOT NULL,
  common_dir_bytes BLOB NOT NULL,
  object_format TEXT NOT NULL,
  capabilities_json TEXT NOT NULL CHECK(json_valid(capabilities_json)),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX repositories_common_dir ON repositories(common_dir_identity);
CREATE TABLE workspace_repositories (
  workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  repo_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE RESTRICT,
  sort_order INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(workspace_id, repo_id)
);
-- 渲染进程只能拿到随机 token，原始路径字节留在主进程侧。
CREATE TABLE path_tokens (
  id TEXT PRIMARY KEY,
  owner_id TEXT NOT NULL,
  raw_path BLOB NOT NULL,
  UNIQUE(owner_id, raw_path)
);
CREATE TABLE executor_profiles (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('api','mock')),
  config_json TEXT NOT NULL CHECK(json_valid(config_json)),
  secret_ref TEXT, -- 只存引用；禁止 API key 明文。
  version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
  disabled_at TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE rule_versions (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('message','review')),
  content_json TEXT NOT NULL CHECK(json_valid(content_json)),
  content_hash TEXT NOT NULL,
  parent_id TEXT REFERENCES rule_versions(id) ON DELETE RESTRICT,
  source TEXT NOT NULL CHECK(source IN ('manual','inferred','seeded')),
  sample_manifest_json TEXT CHECK(sample_manifest_json IS NULL OR json_valid(sample_manifest_json)),
  created_at TEXT NOT NULL
);
CREATE TABLE rule_bindings (
  id TEXT PRIMARY KEY,
  scope_kind TEXT NOT NULL CHECK(scope_kind IN ('global','repository')),
  repo_id TEXT REFERENCES repositories(id) ON DELETE RESTRICT,
  rule_kind TEXT NOT NULL CHECK(rule_kind IN ('message','review')),
  rule_version_id TEXT NOT NULL REFERENCES rule_versions(id) ON DELETE RESTRICT,
  version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
  updated_at TEXT NOT NULL,
  CHECK((scope_kind='global' AND repo_id IS NULL) OR
        (scope_kind='repository' AND repo_id IS NOT NULL))
);
CREATE UNIQUE INDEX rule_binding_global ON rule_bindings(rule_kind) WHERE scope_kind='global';
CREATE UNIQUE INDEX rule_binding_repo ON rule_bindings(repo_id,rule_kind) WHERE scope_kind='repository';
CREATE TABLE blobs (
  digest TEXT PRIMARY KEY CHECK(length(digest)=64),
  byte_length INTEGER NOT NULL CHECK(byte_length>=0),
  storage_relpath TEXT NOT NULL UNIQUE,
  binary INTEGER NOT NULL CHECK(binary IN (0,1)),
  encoding TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX blobs_created ON blobs(created_at);
CREATE TABLE snapshots (
  id TEXT PRIMARY KEY,
  repo_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE RESTRICT,
  repository_name TEXT NOT NULL,
  head_oid TEXT,
  index_tree_oid TEXT NOT NULL,
  object_format TEXT NOT NULL,
  branch_name TEXT,
  manifest_digest TEXT NOT NULL,
  manifest_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(manifest_json)),
  completeness TEXT NOT NULL CHECK(completeness IN ('complete','partial')),
  limitations_json TEXT NOT NULL CHECK(json_valid(limitations_json)),
  captured_at TEXT NOT NULL,
  UNIQUE(id,repo_id)
);
CREATE INDEX snapshots_repo_time ON snapshots(repo_id,captured_at DESC,id);
CREATE INDEX snapshots_captured ON snapshots(captured_at);
CREATE TABLE snapshot_files (
  snapshot_id TEXT NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
  path_key TEXT NOT NULL,
  display_path TEXT NOT NULL,
  raw_path BLOB NOT NULL,
  old_display_path TEXT,
  old_raw_path BLOB,
  change_kind TEXT NOT NULL CHECK(change_kind IN ('added','modified','deleted','renamed','copied','typechanged')),
  before_kind TEXT NOT NULL CHECK(before_kind IN ('absent','stored','omitted','unavailable','gitlink')),
  after_kind TEXT NOT NULL CHECK(after_kind IN ('absent','stored','omitted','unavailable','gitlink')),
  before_blob TEXT REFERENCES blobs(digest) ON DELETE RESTRICT,
  after_blob TEXT REFERENCES blobs(digest) ON DELETE RESTRICT,
  before_git_oid TEXT,
  after_git_oid TEXT,
  before_mode TEXT,
  after_mode TEXT,
  reason_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(reason_json)),
  PRIMARY KEY(snapshot_id,path_key),
  CHECK((before_kind='stored' AND before_blob IS NOT NULL) OR
        (before_kind<>'stored' AND before_blob IS NULL)),
  CHECK((after_kind='stored' AND after_blob IS NOT NULL) OR
        (after_kind<>'stored' AND after_blob IS NULL))
);
CREATE INDEX snapshot_files_before_blob ON snapshot_files(before_blob);
CREATE INDEX snapshot_files_after_blob ON snapshot_files(after_blob);
CREATE TABLE review_sessions (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
  state TEXT NOT NULL CHECK(state IN ('queued','preparing','running','finalizing',
    'cancel_requested','cancelled','completed','failed','interrupted')),
  version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
  intent TEXT NOT NULL DEFAULT '',
  executor_profile_id TEXT REFERENCES executor_profiles(id) ON DELETE RESTRICT,
  prompt_version TEXT NOT NULL,
  review_rule_version_id TEXT REFERENCES rule_versions(id) ON DELETE RESTRICT,
  context_manifest_json TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(context_manifest_json)),
  coverage_json TEXT CHECK(coverage_json IS NULL OR json_valid(coverage_json)),
  last_error_json TEXT CHECK(last_error_json IS NULL OR json_valid(last_error_json)),
  owner_session TEXT,
  progress_json TEXT CHECK(progress_json IS NULL OR json_valid(progress_json)),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  finished_at TEXT
);
CREATE INDEX review_sessions_workspace_time ON review_sessions(workspace_id,created_at DESC,id);
CREATE INDEX review_sessions_state ON review_sessions(state);
CREATE INDEX review_sessions_owner ON review_sessions(owner_session)
  WHERE state IN ('queued','preparing','running','finalizing','cancel_requested');
CREATE TABLE review_snapshots (
  review_id TEXT NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
  snapshot_id TEXT NOT NULL,
  repo_id TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(review_id,snapshot_id),
  UNIQUE(review_id,repo_id),
  FOREIGN KEY(snapshot_id,repo_id) REFERENCES snapshots(id,repo_id) ON DELETE RESTRICT
);
CREATE INDEX review_snapshots_snapshot ON review_snapshots(snapshot_id);
-- 审查实际读到的上下文证据，按 (review, target, path, source) 去重。
-- repo_id 为多态目标标识（Git 仓库 ID 或工作空间 ID），由 service 在事务中校验。
CREATE TABLE context_evidence (
  id TEXT PRIMARY KEY,
  review_id TEXT NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
  repo_id TEXT NOT NULL,
  path_key TEXT NOT NULL,
  source TEXT NOT NULL,
  digest TEXT NOT NULL REFERENCES blobs(digest),
  metadata_json TEXT NOT NULL CHECK(json_valid(metadata_json)),
  UNIQUE(review_id, repo_id, path_key, source)
);
CREATE INDEX context_evidence_digest ON context_evidence(digest);
CREATE TABLE reports (
  id TEXT PRIMARY KEY,
  review_id TEXT NOT NULL UNIQUE REFERENCES review_sessions(id) ON DELETE RESTRICT,
  raw_markdown TEXT NOT NULL,
  markdown_hash TEXT NOT NULL CHECK(length(markdown_hash)=64),
  coverage_json TEXT NOT NULL CHECK(json_valid(coverage_json)),
  metadata_json TEXT NOT NULL CHECK(json_valid(metadata_json)),
  trigger TEXT NOT NULL DEFAULT 'desktop' CHECK(trigger IN ('desktop','cli','mcp','hook')),
  created_at TEXT NOT NULL
);
CREATE INDEX reports_time ON reports(created_at DESC,id);
CREATE INDEX reports_trigger_time ON reports(trigger,created_at DESC,id);
CREATE TABLE scope_decisions (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
  kind TEXT NOT NULL CHECK(kind IN ('reviewed','skipped')),
  report_id TEXT REFERENCES reports(id) ON DELETE RESTRICT,
  created_at TEXT NOT NULL,
  CHECK((kind='reviewed' AND report_id IS NOT NULL) OR (kind='skipped' AND report_id IS NULL))
);
CREATE TABLE decision_snapshots (
  decision_id TEXT NOT NULL REFERENCES scope_decisions(id) ON DELETE CASCADE,
  snapshot_id TEXT NOT NULL,
  repo_id TEXT NOT NULL,
  PRIMARY KEY(decision_id,snapshot_id),
  UNIQUE(decision_id,repo_id),
  FOREIGN KEY(snapshot_id,repo_id) REFERENCES snapshots(id,repo_id) ON DELETE RESTRICT
);
CREATE INDEX decision_snapshots_snapshot ON decision_snapshots(snapshot_id);
CREATE TABLE message_drafts (
  id TEXT PRIMARY KEY,
  repo_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE RESTRICT,
  snapshot_id TEXT NOT NULL,
  rule_version_id TEXT NOT NULL REFERENCES rule_versions(id) ON DELETE RESTRICT,
  text TEXT NOT NULL DEFAULT '',
  edit_version INTEGER NOT NULL DEFAULT 1 CHECK(edit_version>0),
  origin TEXT NOT NULL CHECK(origin IN ('manual','generated','mixed')),
  adopted_generation_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  FOREIGN KEY(snapshot_id,repo_id) REFERENCES snapshots(id,repo_id) ON DELETE RESTRICT
);
CREATE INDEX drafts_repo_time ON message_drafts(repo_id,updated_at DESC,id);
CREATE INDEX drafts_snapshot ON message_drafts(snapshot_id);
CREATE TABLE commit_plans (
  id TEXT PRIMARY KEY,
  repo_id TEXT NOT NULL REFERENCES repositories(id),
  value_json TEXT NOT NULL CHECK(json_valid(value_json)),
  created_at TEXT NOT NULL
);
CREATE TABLE executor_runs (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK(owner_kind IN ('review','message','rule-inference')),
  owner_id TEXT NOT NULL, -- 多态归属，由 service 在事务中校验；不当作随意路径。
  executor_profile_id TEXT REFERENCES executor_profiles(id) ON DELETE RESTRICT,
  attempt_number INTEGER NOT NULL CHECK(attempt_number>0),
  state TEXT NOT NULL CHECK(state IN ('queued','running','cancel_requested','cancelled','completed','failed','interrupted')),
  input_hash TEXT NOT NULL,
  profile_snapshot_json TEXT CHECK(profile_snapshot_json IS NULL OR json_valid(profile_snapshot_json)),
  usage_json TEXT CHECK(usage_json IS NULL OR json_valid(usage_json)),
  error_json TEXT CHECK(error_json IS NULL OR json_valid(error_json)),
  partial_output_relpath TEXT,
  output_manifest_json TEXT CHECK(output_manifest_json IS NULL OR json_valid(output_manifest_json)),
  owner_session TEXT,
  created_at TEXT NOT NULL,
  finished_at TEXT,
  UNIQUE(task_id,attempt_number)
);
CREATE INDEX executor_runs_owner ON executor_runs(owner_session)
  WHERE state IN ('queued','running','cancel_requested');
CREATE TABLE operation_batches (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
  state TEXT NOT NULL CHECK(state IN ('prepared','running','completed','partial','failed','unknown','cancelled')),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE git_operations (
  id TEXT PRIMARY KEY,
  batch_id TEXT REFERENCES operation_batches(id) ON DELETE RESTRICT,
  repo_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE RESTRICT,
  kind TEXT NOT NULL CHECK(kind IN ('stage','unstage','commit','fetch','pull','push','reset')),
  state TEXT NOT NULL CHECK(state IN ('prepared','queued','validating','executing','committing','committed',
    'pushing','completed','rejected_before_commit','failed','commit_failed','committed_push_failed',
    'commit_outcome_unknown','push_outcome_unknown','committed_unverified','cancel_requested','cancelled')),
  version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
  request_hash TEXT NOT NULL,
  request_json TEXT NOT NULL CHECK(json_valid(request_json)),
  snapshot_id TEXT,
  expected_head_oid TEXT,
  expected_index_tree_oid TEXT,
  requested_message TEXT,
  actual_commit_oid TEXT,
  actual_tree_oid TEXT,
  actual_message TEXT,
  remote_name TEXT,
  target_ref TEXT,
  error_json TEXT CHECK(error_json IS NULL OR json_valid(error_json)),
  owner_session TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  finished_at TEXT,
  FOREIGN KEY(snapshot_id,repo_id) REFERENCES snapshots(id,repo_id) ON DELETE RESTRICT
);
CREATE INDEX operations_repo_time ON git_operations(repo_id,created_at DESC,id);
CREATE INDEX operations_state ON git_operations(state);
CREATE INDEX operations_batch ON git_operations(batch_id);
CREATE INDEX operations_snapshot ON git_operations(snapshot_id);
CREATE INDEX git_operations_owner ON git_operations(owner_session)
  WHERE state IN ('prepared','queued','validating','executing','committing','pushing','cancel_requested');
CREATE TABLE workspace_ui_state (
  workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
  value_json TEXT NOT NULL CHECK(json_valid(value_json)),
  version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
  updated_at TEXT NOT NULL
);
-- 仓库级信任授权表（按 Git common_dir_identity 绑定，绝不存于仓库内）。
CREATE TABLE trusted_repositories (
  common_dir_identity TEXT PRIMARY KEY,
  display_path TEXT NOT NULL,
  source TEXT NOT NULL CHECK(source IN ('cli-trust','project-integrate','desktop')),
  created_at TEXT NOT NULL
);

-- service 还需要在一个事务中校验范围一致、任务终态与规则 kind。
-- 以下触发器防止最明显的误归档 / 原位覆盖，不声称替代全部业务状态机。
CREATE TRIGGER report_requires_finalizing_review
BEFORE INSERT ON reports
WHEN NOT EXISTS(SELECT 1 FROM review_sessions r WHERE r.id=NEW.review_id AND r.state IN ('finalizing','completed'))
BEGIN SELECT RAISE(ABORT,'report requires finalizing/completed review'); END;
CREATE TRIGGER report_immutable BEFORE UPDATE ON reports
BEGIN SELECT RAISE(ABORT,'report is immutable'); END;
CREATE TRIGGER rule_version_immutable BEFORE UPDATE ON rule_versions
BEGIN SELECT RAISE(ABORT,'rule version is immutable'); END;
CREATE TRIGGER snapshot_immutable BEFORE UPDATE ON snapshots
BEGIN SELECT RAISE(ABORT,'snapshot is immutable'); END;
CREATE TRIGGER snapshot_file_immutable BEFORE UPDATE ON snapshot_files
BEGIN SELECT RAISE(ABORT,'snapshot file is immutable'); END;
CREATE TRIGGER blob_metadata_immutable BEFORE UPDATE ON blobs
WHEN NEW.digest IS NOT OLD.digest
  OR NEW.byte_length IS NOT OLD.byte_length
  OR NEW.storage_relpath IS NOT OLD.storage_relpath
  OR NEW.binary IS NOT OLD.binary
  OR NEW.encoding IS NOT OLD.encoding
BEGIN SELECT RAISE(ABORT,'blob metadata is immutable'); END;
