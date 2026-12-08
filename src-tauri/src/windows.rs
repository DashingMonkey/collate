use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tokio::sync::oneshot;

/// 前端允许通过 `settings.set("shell", ...)` 修改的全局偏好键。
/// `lastClosedWorkspaceId` 与历史兼容字段 `activeId` 由 Rust 侧独占维护，避免多窗口并发互相覆盖。
const FRONTEND_SHELL_KEYS: &[&str] = &[
    "theme",
    "accent",
    "locale",
    "aiLanguage",
    "soundEnabled",
    "profileId",
    "selectedModel",
    "multiModelEnabled",
    "selectedModels",
];

pub struct PendingFlush {
    pub id: String,
    pub tx: oneshot::Sender<bool>,
}

struct WindowEntry {
    workspace_id: Option<String>,
    last_focused_at: Instant,
    closing: bool,
    close_in_progress: bool,
    pending_flush: Option<PendingFlush>,
    event_seq: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// 目标工作空间已在另一窗口打开：返回目标窗口 label，以及当前调用方是否为空白窗（为空白窗时应自动关闭）。
    FocusedExisting {
        target_label: String,
        should_close_caller: bool,
    },
    /// 当前窗口成功认领该工作空间（或本就持有该工作空间）。
    Claimed,
    /// 当前窗口解绑为空白状态。
    Cleared,
}

/// 进程内多窗口注册表：唯一权威记录窗口与工作空间的 1:1 占用关系、每窗独立事件序号及关闭/落盘状态。
pub struct WindowRegistry {
    next_id: AtomicU64,
    entries: Mutex<HashMap<String, WindowEntry>>,
}

impl WindowRegistry {
    pub fn new() -> Self {
        Self {
            // 首个冷启动窗口使用 config 中的 "main"，后续动态窗口从 "win-2" 递增，避免与刚销毁窗口撞名。
            next_id: AtomicU64::new(2),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn next_window_label(&self) -> String {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.contains_key("main") && self.next_id.load(Ordering::SeqCst) == 2 {
            return "main".to_string();
        }
        drop(guard);
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        format!("win-{id}")
    }

    pub fn register(&self, label: impl Into<String>, workspace_id: Option<String>) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            label.into(),
            WindowEntry {
                workspace_id: workspace_id.filter(|s| !s.is_empty()),
                last_focused_at: Instant::now(),
                closing: false,
                close_in_progress: false,
                pending_flush: None,
                event_seq: AtomicU64::new(0),
            },
        );
    }

    pub fn remove(&self, label: &str) -> Option<Option<String>> {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(label).map(|entry| entry.workspace_id)
    }

    pub fn contains(&self, label: &str) -> bool {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(label)
    }

    pub fn touch_focus(&self, label: &str) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label) {
            entry.last_focused_at = Instant::now();
        }
    }

    pub fn workspace_of(&self, label: &str) -> Option<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(label).and_then(|e| e.workspace_id.clone())
    }

    pub fn window_for_workspace(&self, workspace_id: &str) -> Option<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find_map(|(label, entry)| {
            if !entry.closing && entry.workspace_id.as_deref() == Some(workspace_id) {
                Some(label.clone())
            } else {
                None
            }
        })
    }

    /// 返回当前所有活跃窗口占用的工作空间映射：`workspaceId -> windowLabel`。
    pub fn opened_workspaces(&self) -> HashMap<String, String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = HashMap::new();
        for (label, entry) in guard.iter() {
            if !entry.closing
                && let Some(ws) = entry.workspace_id.as_ref()
            {
                map.insert(ws.clone(), label.clone());
            }
        }
        map
    }

    pub fn all_labels(&self) -> Vec<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.keys().cloned().collect()
    }

    pub fn non_empty_labels(&self) -> Vec<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter_map(|(label, entry)| entry.workspace_id.as_ref().map(|_| label.clone()))
            .collect()
    }

    pub fn active_count(&self) -> usize {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.values().filter(|e| !e.closing).count()
    }

    pub fn other_window_count(&self, exclude_label: &str) -> usize {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|(label, entry)| label.as_str() != exclude_label && !entry.closing)
            .count()
    }

    /// 原子认领工作空间：
    /// - 若目标工作空间已被另一存活窗口占用，返回 `FocusedExisting`；当调用方为空白窗口时标记其关闭并移除占位；
    /// - 若未被其他窗口占用，则更新当前窗口绑定并返回 `Claimed`；
    /// - 传入 `None` 或空串时解绑为空白窗口。
    pub fn claim_workspace(
        &self,
        caller_label: &str,
        target_workspace_id: Option<&str>,
    ) -> ClaimOutcome {
        let target = target_workspace_id.map(str::trim).filter(|s| !s.is_empty());
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());

        let Some(ws_id) = target else {
            if let Some(entry) = guard.get_mut(caller_label) {
                entry.workspace_id = None;
            }
            return ClaimOutcome::Cleared;
        };

        let existing_other = guard.iter().find_map(|(label, entry)| {
            if label != caller_label
                && !entry.closing
                && entry.workspace_id.as_deref() == Some(ws_id)
            {
                Some(label.clone())
            } else {
                None
            }
        });

        if let Some(target_label) = existing_other {
            let should_close_caller = guard
                .get(caller_label)
                .is_some_and(|entry| entry.workspace_id.is_none());
            if should_close_caller && let Some(entry) = guard.get_mut(caller_label) {
                entry.closing = true;
                entry.close_in_progress = true;
            }
            return ClaimOutcome::FocusedExisting {
                target_label,
                should_close_caller,
            };
        }

        if let Some(entry) = guard.get_mut(caller_label) {
            entry.workspace_id = Some(ws_id.to_string());
        } else {
            guard.insert(
                caller_label.to_string(),
                WindowEntry {
                    workspace_id: Some(ws_id.to_string()),
                    last_focused_at: Instant::now(),
                    closing: false,
                    close_in_progress: false,
                    pending_flush: None,
                    event_seq: AtomicU64::new(0),
                },
            );
        }
        ClaimOutcome::Claimed
    }

    /// 遗忘工作空间时释放占用它的窗口，返回受影响窗口 label 列表。
    pub fn release_workspace(&self, workspace_id: &str) -> Vec<String> {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut affected = Vec::new();
        for (label, entry) in guard.iter_mut() {
            if entry.workspace_id.as_deref() == Some(workspace_id) {
                entry.workspace_id = None;
                affected.push(label.clone());
            }
        }
        affected
    }

    /// 返回最近聚焦过的非空工作空间（用于 Cmd+Q 一次性退出多窗口时记忆默认工作空间）。
    pub fn most_recent_non_empty_workspace(&self) -> Option<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter_map(|e| e.workspace_id.as_ref().map(|ws| (e.last_focused_at, ws)))
            .max_by_key(|(ts, _)| *ts)
            .map(|(_, ws)| ws.clone())
    }

    /// 返回最近聚焦过的活跃窗口 label（用于 macOS Dock 点击 Reopen 恢复焦点）。
    pub fn most_recent_window(&self) -> Option<String> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|(_, e)| !e.closing)
            .max_by_key(|(_, e)| e.last_focused_at)
            .map(|(label, _)| label.clone())
    }

    pub fn next_event_seq(&self, label: &str) -> Option<u64> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(label)
            .map(|entry| entry.event_seq.fetch_add(1, Ordering::SeqCst) + 1)
    }

    pub fn try_begin_close(&self, label: &str) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.get_mut(label) else {
            return false;
        };
        if entry.closing || entry.close_in_progress {
            return false;
        }
        entry.close_in_progress = true;
        true
    }

    pub fn abort_close(&self, label: &str) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label) {
            entry.closing = false;
            entry.close_in_progress = false;
            entry.pending_flush = None;
        }
    }

    pub fn set_closing(&self, label: &str, closing: bool) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label) {
            entry.closing = closing;
        }
    }

    pub fn is_closing(&self, label: &str) -> bool {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(label).is_some_and(|e| e.closing)
    }

    pub fn set_all_closing(&self, closing: bool) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for entry in guard.values_mut() {
            entry.closing = closing;
            if !closing {
                entry.close_in_progress = false;
                entry.pending_flush = None;
            }
        }
    }

    pub fn set_pending_flush(&self, label: &str, flush: PendingFlush) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label) {
            entry.pending_flush = Some(flush);
        }
    }

    pub fn resolve_flush(&self, label: &str, id: &str, ok: bool) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label)
            && entry.pending_flush.as_ref().is_some_and(|p| p.id == id)
            && let Some(pending) = entry.pending_flush.take()
        {
            let _ = pending.tx.send(ok);
            return;
        }
        for entry in guard.values_mut() {
            if entry.pending_flush.as_ref().is_some_and(|p| p.id == id)
                && let Some(pending) = entry.pending_flush.take()
            {
                let _ = pending.tx.send(ok);
                return;
            }
        }
    }

    pub fn clear_pending_flush(&self, label: &str, id: Option<&str>) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(label) {
            let should_clear = match id {
                Some(target) => entry.pending_flush.as_ref().is_some_and(|p| p.id == target),
                None => entry.pending_flush.is_some(),
            };
            if should_clear {
                entry.pending_flush.take();
            }
        }
    }
}

/// 冷启动首个窗口的工作空间解析：
/// 优先恢复「最后一个关闭的工作空间」（`lastClosedWorkspaceId`，兼容旧版 `activeId`）；
/// 若原工作空间已被遗忘或不存在，则回退到首个可用工作空间；若全部为空则返回 `None` 进入欢迎页。
pub fn resolve_initial_workspace_id(
    saved_shell: Option<&Value>,
    workspaces: &[Value],
) -> Option<String> {
    let visible: Vec<&str> = workspaces
        .iter()
        .filter(|w| w.get("forgotten").and_then(Value::as_bool) != Some(true))
        .filter_map(|w| w.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .collect();
    if visible.is_empty() {
        return None;
    }

    let preferred = saved_shell
        .and_then(|s| s.get("lastClosedWorkspaceId").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .or_else(|| {
            saved_shell
                .and_then(|s| s.get("activeId").and_then(Value::as_str))
                .filter(|id| !id.is_empty())
        });

    if let Some(id) = preferred
        && visible.contains(&id)
    {
        return Some(id.to_string());
    }

    Some(visible[0].to_string())
}

/// 合并前端发来的 `shell` 全局设置补丁，严禁覆盖 Rust 侧维护的 `lastClosedWorkspaceId` / `activeId`。
pub fn merge_shell_setting(existing: Option<&Value>, patch: &Value) -> Value {
    let mut base = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(patch_obj) = patch.as_object() {
        for &key in FRONTEND_SHELL_KEYS {
            if let Some(val) = patch_obj.get(key) {
                base.insert(key.to_string(), val.clone());
            }
        }
    }
    Value::Object(base)
}

/// 由 Rust 侧写入「最后一个关闭的工作空间」，并同步维护历史兼容键 `activeId`。
pub fn with_last_closed_workspace(existing: Option<&Value>, workspace_id: Option<&str>) -> Value {
    let mut base = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match workspace_id.filter(|s| !s.is_empty()) {
        Some(id) => {
            base.insert("lastClosedWorkspaceId".to_string(), json!(id));
            base.insert("activeId".to_string(), json!(id));
        }
        None => {
            base.remove("lastClosedWorkspaceId");
            base.remove("activeId");
        }
    }
    Value::Object(base)
}

/// 按工作空间作用域合并 `workspaceUi`（含 `workspaces` 与 `drafts`），彻底防止多窗口互相覆盖。
/// 支持两种输入形态：
/// 1. 作用域补丁：`{ workspaceId, ui?, drafts? }`（推荐，多窗口并发安全）；
/// 2. 传统全量对象：`{ workspaces?, drafts? }`（按键合并，不丢弃其他工作空间记录）。
pub fn merge_workspace_ui_setting(existing: Option<&Value>, patch: &Value) -> Value {
    let mut workspaces = existing
        .and_then(|v| v.get("workspaces"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut drafts = existing
        .and_then(|v| v.get("drafts"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(obj) = patch.as_object() {
        if let Some(ws_id) = obj
            .get("workspaceId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(ui) = obj.get("ui")
                && ui.is_object()
            {
                workspaces.insert(ws_id.to_string(), ui.clone());
            }
            if let Some(patch_drafts) = obj.get("drafts").and_then(Value::as_object) {
                for (repo_id, draft) in patch_drafts {
                    drafts.insert(repo_id.clone(), draft.clone());
                }
            }
        } else {
            if let Some(patch_ws) = obj.get("workspaces").and_then(Value::as_object) {
                for (ws_id, ui) in patch_ws {
                    if !ws_id.is_empty() && ui.is_object() {
                        workspaces.insert(ws_id.clone(), ui.clone());
                    }
                }
            }
            if let Some(patch_drafts) = obj.get("drafts").and_then(Value::as_object) {
                for (repo_id, draft) in patch_drafts {
                    drafts.insert(repo_id.clone(), draft.clone());
                }
            }
        }
    }

    let mut out = Map::new();
    out.insert("workspaces".to_string(), Value::Object(workspaces));
    out.insert("drafts".to_string(), Value::Object(drafts));
    Value::Object(out)
}

pub fn format_window_title(workspace_name: Option<&str>) -> String {
    match workspace_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => format!("{name} — Collate"),
        None => "Collate".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn empty_window_selecting_already_opened_workspace_focuses_existing_and_closes_self() {
        let reg = WindowRegistry::new();
        reg.register("main", Some("ws-a".to_string()));
        reg.register("win-2", None);

        let outcome = reg.claim_workspace("win-2", Some("ws-a"));
        assert_eq!(
            outcome,
            ClaimOutcome::FocusedExisting {
                target_label: "main".to_string(),
                should_close_caller: true,
            }
        );
        // 空白窗口已被标记 closing，不应再计入活跃窗口数。
        assert!(reg.is_closing("win-2"));
        assert_eq!(reg.active_count(), 1);
        assert_eq!(reg.workspace_of("main").as_deref(), Some("ws-a"));
    }

    #[test]
    fn non_empty_window_selecting_already_opened_workspace_focuses_existing_without_closing_self() {
        let reg = WindowRegistry::new();
        reg.register("main", Some("ws-a".to_string()));
        reg.register("win-2", Some("ws-b".to_string()));

        let outcome = reg.claim_workspace("win-2", Some("ws-a"));
        assert_eq!(
            outcome,
            ClaimOutcome::FocusedExisting {
                target_label: "main".to_string(),
                should_close_caller: false,
            }
        );
        assert!(!reg.is_closing("win-2"));
        assert_eq!(reg.workspace_of("win-2").as_deref(), Some("ws-b"));
    }

    #[test]
    fn window_can_switch_to_unoccupied_workspace_and_release_previous() {
        let reg = WindowRegistry::new();
        reg.register("main", Some("ws-a".to_string()));
        reg.register("win-2", None);

        assert_eq!(
            reg.claim_workspace("main", Some("ws-b")),
            ClaimOutcome::Claimed
        );
        // 原 ws-a 已释放，win-2 可以立即打开 ws-a。
        assert_eq!(
            reg.claim_workspace("win-2", Some("ws-a")),
            ClaimOutcome::Claimed
        );
        assert_eq!(reg.window_for_workspace("ws-a").as_deref(), Some("win-2"));
        assert_eq!(reg.window_for_workspace("ws-b").as_deref(), Some("main"));
    }

    #[test]
    fn resolves_last_closed_workspace_and_falls_back_when_forgotten() {
        let workspaces = vec![
            json!({ "id": "ws-a", "forgotten": false }),
            json!({ "id": "ws-b", "forgotten": false }),
            json!({ "id": "ws-c", "forgotten": true }),
        ];

        let shell_b = json!({ "lastClosedWorkspaceId": "ws-b", "activeId": "ws-a" });
        assert_eq!(
            resolve_initial_workspace_id(Some(&shell_b), &workspaces).as_deref(),
            Some("ws-b")
        );

        // 兼容旧版只存 activeId 的配置。
        let legacy = json!({ "activeId": "ws-b" });
        assert_eq!(
            resolve_initial_workspace_id(Some(&legacy), &workspaces).as_deref(),
            Some("ws-b")
        );

        // 上次关闭的工作空间已被遗忘时，回退到首个可见工作空间。
        let forgotten = json!({ "lastClosedWorkspaceId": "ws-c" });
        assert_eq!(
            resolve_initial_workspace_id(Some(&forgotten), &workspaces).as_deref(),
            Some("ws-a")
        );

        // 无可用工作空间时进入欢迎页。
        let all_forgotten = vec![json!({ "id": "ws-c", "forgotten": true })];
        assert_eq!(
            resolve_initial_workspace_id(Some(&shell_b), &all_forgotten),
            None
        );
    }

    #[test]
    fn shell_patch_preserves_rust_owned_last_closed_workspace_id() {
        let existing = json!({
            "theme": "light",
            "accent": "copper",
            "lastClosedWorkspaceId": "ws-b",
            "activeId": "ws-b"
        });
        // 即使前端传入了 activeId 或 lastClosedWorkspaceId，也不得覆盖 Rust 侧记录。
        let merged = merge_shell_setting(
            Some(&existing),
            &json!({
                "theme": "dark",
                "activeId": "",
                "lastClosedWorkspaceId": "ws-a"
            }),
        );
        assert_eq!(merged["theme"], json!("dark"));
        assert_eq!(merged["accent"], json!("copper"));
        assert_eq!(merged["lastClosedWorkspaceId"], json!("ws-b"));
        assert_eq!(merged["activeId"], json!("ws-b"));
    }

    #[test]
    fn workspace_ui_scoped_patch_prevents_cross_window_overwrite() {
        let initial = json!({
            "workspaces": {
                "ws-a": { "sidebar": "commit", "leftWidth": 360 },
                "ws-b": { "sidebar": "history", "leftWidth": 400 }
            },
            "drafts": {
                "repo-a": { "text": "feat: a", "version": 1, "edit": 1 },
                "repo-b": { "text": "fix: b", "version": 2, "edit": 3 }
            }
        });

        // 窗口 A 仅提交 ws-a 与 repo-a 的补丁，绝不能抹掉窗口 B 的 ws-b 与 repo-b。
        let after_a = merge_workspace_ui_setting(
            Some(&initial),
            &json!({
                "workspaceId": "ws-a",
                "ui": { "sidebar": "reports", "leftWidth": 380 },
                "drafts": {
                    "repo-a": { "text": "feat: a updated", "version": 1, "edit": 2 }
                }
            }),
        );
        assert_eq!(after_a["workspaces"]["ws-a"]["sidebar"], json!("reports"));
        assert_eq!(after_a["workspaces"]["ws-b"]["sidebar"], json!("history"));
        assert_eq!(
            after_a["drafts"]["repo-a"]["text"],
            json!("feat: a updated")
        );
        assert_eq!(after_a["drafts"]["repo-b"]["text"], json!("fix: b"));
    }

    #[test]
    fn most_recent_non_empty_workspace_tracks_focus_order_and_ignores_empty_windows() {
        let reg = WindowRegistry::new();
        reg.register("main", Some("ws-a".to_string()));
        thread::sleep(Duration::from_millis(5));
        reg.register("win-2", Some("ws-b".to_string()));
        thread::sleep(Duration::from_millis(5));
        reg.register("win-3", None);
        reg.touch_focus("win-3");

        assert_eq!(
            reg.most_recent_non_empty_workspace().as_deref(),
            Some("ws-b")
        );
        thread::sleep(Duration::from_millis(5));
        reg.touch_focus("main");
        assert_eq!(
            reg.most_recent_non_empty_workspace().as_deref(),
            Some("ws-a")
        );
    }

    #[test]
    fn per_window_event_seq_increments_independently() {
        let reg = WindowRegistry::new();
        reg.register("main", Some("ws-a".to_string()));
        reg.register("win-2", Some("ws-b".to_string()));

        assert_eq!(reg.next_event_seq("main"), Some(1));
        assert_eq!(reg.next_event_seq("main"), Some(2));
        assert_eq!(reg.next_event_seq("win-2"), Some(1));
        assert_eq!(reg.next_event_seq("main"), Some(3));
        assert_eq!(reg.next_event_seq("win-2"), Some(2));
    }

    #[test]
    fn formats_window_title_with_workspace_name() {
        assert_eq!(format_window_title(None), "Collate");
        assert_eq!(format_window_title(Some("   ")), "Collate");
        assert_eq!(
            format_window_title(Some("Collate-App")),
            "Collate-App — Collate"
        );
    }

    #[test]
    fn shell_patch_persists_multi_model_selection_without_overwriting_workspace_id() {
        let existing = json!({
            "theme": "light",
            "lastClosedWorkspaceId": "ws-keep",
            "activeId": "ws-keep"
        });
        let merged = merge_shell_setting(
            Some(&existing),
            &json!({
                "multiModelEnabled": true,
                "selectedModels": [
                    { "profileId": "p1", "model": "claude-sonnet-4-5" },
                    { "profileId": "p2", "model": "gpt-5" }
                ],
                "activeId": "should-not-overwrite"
            }),
        );
        assert_eq!(merged["multiModelEnabled"], json!(true));
        assert_eq!(merged["selectedModels"].as_array().unwrap().len(), 2);
        assert_eq!(merged["selectedModels"][1]["model"], json!("gpt-5"));
        assert_eq!(merged["lastClosedWorkspaceId"], json!("ws-keep"));
        assert_eq!(merged["activeId"], json!("ws-keep"));
    }

    #[test]
    fn shell_patch_persists_sound_enabled_without_overwriting_workspace_id() {
        let existing = json!({
            "theme": "light",
            "lastClosedWorkspaceId": "ws-keep",
            "activeId": "ws-keep"
        });
        let merged = merge_shell_setting(
            Some(&existing),
            &json!({
                "soundEnabled": true,
                "activeId": "should-not-overwrite"
            }),
        );
        assert_eq!(merged["soundEnabled"], json!(true));
        assert_eq!(merged["lastClosedWorkspaceId"], json!("ws-keep"));
        assert_eq!(merged["activeId"], json!("ws-keep"));
    }
}
