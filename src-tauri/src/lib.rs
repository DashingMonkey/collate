mod cli_install;
mod commits;
mod sound;
mod updates;
mod windows;

use crate::{
    sound::{SoundCue, SoundService, resolve_shell_sound_enabled},
    windows::{
        ClaimOutcome, PendingFlush, WindowRegistry, format_window_title, merge_shell_setting,
        merge_workspace_ui_setting, resolve_initial_workspace_id, with_last_closed_workspace,
    },
};
use collate_core::error::AppError;
use collate_engine::{
    core_bridge::CoreHandle,
    credentials::{CredentialVault, ProfileCredentialService},
    executor::{Executor, MessageStreamEvent},
    i18n::{
        Locale, collate_error, current_locale, desktop_t, parse_ai_language_preference,
        resolve_locale_preference, resolve_system_locale, set_desktop_locale,
    },
    skill_marketplace::{MarketplaceListMode, SkillMarketplace},
    skills::SkillStore,
};
use serde_json::{Value, json};
#[cfg(not(windows))]
use std::process::Command;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, LogicalPosition, Manager, State, Theme, WebviewWindow, WindowEvent,
    webview::PageLoadEvent, window::Color,
};
use tokio::sync::{Notify, oneshot};
use url::Url;
use uuid::Uuid;

const DEFAULT_EXCLUSIONS: &[&str] = &[".env*", "*.pem", "*.key", "id_rsa", "id_ed25519"];
const ALLOWED_SETTING_KEYS: &[&str] = &["shell", "workspaceUi", "consistencyMode", "exclusions"];
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(8);
const WINDOW_CASCADE_OFFSET_PX: f64 = 28.0;
#[cfg(target_os = "macos")]
const MENU_NEW_WINDOW_ID: &str = "menu.newWindow";

const ALLOWED_METHODS: &[&str] = &[
    "app.capabilities",
    "app.keepOpen",
    "app.flushComplete",
    "app.copy",
    "app.openExternal",
    "app.checkUpdates",
    "app.previewSound",
    "window.minimize",
    "window.toggleMaximize",
    "window.close",
    "window.state",
    "workspace.open",
    "workspace.activate",
    "workspace.opened",
    "workspace.list",
    "workspace.forget",
    "workspace.pin",
    "workspace.setTrust",
    "workspace.reveal",
    "trust.list",
    "cli.status",
    "cli.install",
    "cli.uninstall",
    "repository.list",
    "repository.discover",
    "repository.tree",
    "files.list",
    "files.search",
    "files.read",
    "git.status",
    "git.configure",
    "git.stage",
    "git.unstage",
    "git.diff",
    "git.history",
    "git.commitFiles",
    "git.commitDetail",
    "git.commitDiff",
    "git.fetch",
    "git.pull",
    "git.push",
    "git.prepareReset",
    "git.reset",
    "snapshot.diff",
    "reviews.start",
    "reviews.startBatch",
    "reviews.resume",
    "reviews.skip",
    "reviews.tasks",
    "reviews.cancel",
    "reports.list",
    "reports.get",
    "reports.readFile",
    "reports.delete",
    "reports.deleteBatch",
    "reports.export",
    "storage.gc",
    "diagrams.repair",
    "messages.getDraft",
    "messages.save",
    "messages.generate",
    "messages.cancel",
    "rules.get",
    "rules.save",
    "rules.reset",
    "rules.infer",
    "profiles.list",
    "profiles.save",
    "profiles.disable",
    "profiles.test",
    "profiles.fetchModels",
    "commits.submit",
    "operations.list",
    "operations.inspect",
    "operations.reconcile",
    "settings.get",
    "settings.set",
    "skills.list",
    "skills.marketplaceList",
    "skills.marketplaceInstall",
    "skills.import",
    "skills.create",
    "skills.read",
    "skills.update",
    "skills.pull",
    "skills.remove",
    "skills.toggle",
];

const WRITE_METHODS: &[&str] = &[
    "workspace.open",
    "workspace.activate",
    "workspace.forget",
    "workspace.pin",
    "workspace.setTrust",
    "cli.install",
    "cli.uninstall",
    "repository.discover",
    "git.configure",
    "git.stage",
    "git.unstage",
    "git.fetch",
    "git.pull",
    "git.push",
    "git.prepareReset",
    "git.reset",
    "commits.submit",
    "messages.save",
    "rules.save",
    "rules.reset",
    "profiles.save",
    "profiles.disable",
    "operations.reconcile",
    "settings.set",
    "reviews.skip",
    "reports.delete",
    "reports.deleteBatch",
    "storage.gc",
    "skills.marketplaceInstall",
    "skills.import",
    "skills.create",
    "skills.update",
    "skills.pull",
    "skills.remove",
    "skills.toggle",
];

const API_TASK_METHODS: &[&str] = &[
    "reviews.start",
    "reviews.startBatch",
    "reviews.resume",
    "messages.generate",
    "rules.infer",
    "diagrams.repair",
    "profiles.test",
    "profiles.fetchModels",
];

#[cfg(test)]
const READ_OR_CONTROL_METHODS: &[&str] = &[
    "app.capabilities",
    "app.keepOpen",
    "app.flushComplete",
    "app.copy",
    "app.openExternal",
    "app.checkUpdates",
    "app.previewSound",
    "window.minimize",
    "window.toggleMaximize",
    "window.close",
    "window.state",
    "workspace.opened",
    "workspace.list",
    "workspace.reveal",
    "trust.list",
    "cli.status",
    "repository.list",
    "repository.tree",
    "files.list",
    "files.search",
    "files.read",
    "git.status",
    "git.diff",
    "git.history",
    "git.commitFiles",
    "git.commitDetail",
    "git.commitDiff",
    "snapshot.diff",
    "reviews.tasks",
    "reviews.cancel",
    "reports.list",
    "reports.get",
    "reports.readFile",
    "reports.export",
    "messages.getDraft",
    "messages.cancel",
    "rules.get",
    "profiles.list",
    "operations.list",
    "operations.inspect",
    "settings.get",
    "skills.list",
    "skills.marketplaceList",
    "skills.read",
];

fn allowed_methods() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| ALLOWED_METHODS.iter().copied().collect())
}

fn is_write_method(method: &str) -> bool {
    WRITE_METHODS.contains(&method)
}

fn is_api_task_method(method: &str) -> bool {
    API_TASK_METHODS.contains(&method)
}

fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

fn build_review_updated_event(task: Value) -> Value {
    let workspace_id = task
        .get("workspaceId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut payload = json!({
        "topic": "review.updated",
        "task": task,
    });
    if let (Some(ws), Some(obj)) = (workspace_id, payload.as_object_mut()) {
        obj.insert("workspaceId".to_string(), json!(ws));
    }
    payload
}

struct EventBus {
    app: AppHandle,
    windows: Arc<WindowRegistry>,
    session_id: String,
}

impl EventBus {
    fn emit_to_window(&self, label: &str, mut payload: Value) {
        let Some(seq) = self.windows.next_event_seq(label) else {
            return;
        };
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("seq".to_string(), json!(seq));
            obj.insert("sessionId".to_string(), json!(self.session_id));
        }
        let _ = self.app.emit_to(label, "collate:event", payload);
    }

    fn emit_all_windows(&self, payload: Value) {
        for label in self.windows.all_labels() {
            self.emit_to_window(&label, payload.clone());
        }
    }

    fn emit_to_workspace(&self, workspace_id: &str, payload: Value) {
        if let Some(label) = self.windows.window_for_workspace(workspace_id) {
            self.emit_to_window(&label, payload);
        }
    }

    fn emit_review_updated(&self, task: Value) {
        let ev = build_review_updated_event(task);
        let ws = ev
            .get("workspaceId")
            .and_then(Value::as_str)
            .map(String::from);
        if let Some(ws) = ws.as_deref() {
            self.emit_to_workspace(ws, ev);
        } else {
            self.emit_all_windows(ev);
        }
    }

    fn emit_message_stream(&self, ev: MessageStreamEvent) {
        let ws = ev.workspace_id.clone();
        let mut payload = json!({ "topic": "message.stream", "messageStream": ev });
        if let (Some(workspace_id), Some(obj)) = (&ws, payload.as_object_mut()) {
            obj.insert("workspaceId".to_string(), json!(workspace_id));
        }
        if let Some(workspace_id) = ws.as_deref() {
            self.emit_to_workspace(workspace_id, payload);
        } else {
            self.emit_all_windows(payload);
        }
    }

    fn emit_window_state(&self, label: &str, maximized: bool, full_screen: bool) {
        self.emit_to_window(
            label,
            json!({
                "topic": "window.state",
                "maximized": maximized,
                "fullScreen": full_screen,
            }),
        );
    }

    fn emit_app_closing(&self, label: &str, closing: bool, error: Option<AppError>) {
        let mut payload = json!({
            "topic": "app.closing",
            "closing": closing,
        });
        if let (Some(err), Some(obj)) = (error, payload.as_object_mut()) {
            obj.insert("error".to_string(), json!(err));
        }
        self.emit_to_window(label, payload);
    }

    fn emit_flush_drafts(&self, label: &str, request_id: &str) {
        self.emit_to_window(
            label,
            json!({
                "topic": "app.flushDrafts",
                "requestId": request_id,
            }),
        );
    }

    fn emit_repository_invalidated_window(&self, label: &str) {
        self.emit_to_window(label, json!({ "topic": "repository.invalidated" }));
    }

    fn emit_repository_invalidated_workspace(&self, workspace_id: &str) {
        self.emit_to_workspace(
            workspace_id,
            json!({
                "topic": "repository.invalidated",
                "workspaceId": workspace_id,
            }),
        );
    }

    fn emit_settings_changed(&self, key: &str, value: Value) {
        self.emit_all_windows(json!({
            "topic": "settings.changed",
            "key": key,
            "value": value,
        }));
    }

    fn emit_profiles_changed(&self) {
        self.emit_all_windows(json!({ "topic": "profiles.changed" }));
    }

    fn emit_skills_changed(&self) {
        self.emit_all_windows(json!({ "topic": "skills.changed" }));
    }

    fn emit_workspaces_changed(&self) {
        self.emit_all_windows(json!({ "topic": "workspaces.changed" }));
    }

    fn emit_workspaces_opened(&self, opened: HashMap<String, String>) {
        self.emit_all_windows(json!({
            "topic": "windows.workspacesChanged",
            "opened": opened,
        }));
    }
}

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
    drained: Arc<Notify>,
}

impl InFlightGuard {
    fn acquire(counter: &Arc<AtomicUsize>, drained: &Arc<Notify>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self {
            counter: Arc::clone(counter),
            drained: Arc::clone(drained),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.counter.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.drained.notify_waiters();
        }
    }
}

pub struct AppState {
    pub core: CoreHandle,
    pub credentials: Arc<ProfileCredentialService>,
    pub skills: Arc<SkillStore>,
    pub marketplace: Arc<SkillMarketplace>,
    pub executor: Arc<Executor>,
    pub sound: Arc<SoundService>,
    pub windows: Arc<WindowRegistry>,
    events: Arc<EventBus>,
    pub system_locale: Locale,
    shell_appearance: std::sync::Mutex<(bool, &'static str)>,
    app_closing: AtomicBool,
    quitting: AtomicBool,
    quit_in_progress: AtomicBool,
    settings_lock: tokio::sync::Mutex<()>,
    in_flight_writes: Arc<AtomicUsize>,
    writes_drained: Arc<Notify>,
    in_flight_api_tasks: Arc<AtomicUsize>,
    api_drained: Arc<Notify>,
}

impl AppState {
    async fn wait_writes_drained(&self) {
        while self.in_flight_writes.load(Ordering::SeqCst) > 0 {
            let notified = self.writes_drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_writes.load(Ordering::SeqCst) == 0 {
                break;
            }
            notified.await;
        }
    }

    async fn wait_api_drained(&self) {
        while self.in_flight_api_tasks.load(Ordering::SeqCst) > 0 {
            let notified = self.api_drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_api_tasks.load(Ordering::SeqCst) == 0 {
                break;
            }
            notified.await;
        }
    }
}

fn resolve_data_root(app: &AppHandle) -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("COLLATE_DATA_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    app.path()
        .app_data_dir()
        .map_err(|e| format!("无法解析应用数据目录: {e}"))
}

fn open_external_url(raw: &str) -> Result<(), AppError> {
    let parsed = Url::parse(raw)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "ipc.externalUrlProtocol", &[]))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "ipc.externalUrlProtocol",
            &[],
        ));
    }
    let href = parsed.as_str();
    #[cfg(windows)]
    {
        win_shell::open_url(href)
    }
    #[cfg(not(windows))]
    {
        let status = {
            #[cfg(target_os = "macos")]
            {
                Command::new("open").arg(href).status()
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                Command::new("xdg-open").arg(href).status()
            }
        };
        match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(AppError::i18n(
                "INTERNAL_ERROR",
                "generic.operationFailed",
                format!("打开外部链接失败（退出码 {:?}）", s.code()),
            )),
            Err(e) => Err(AppError::i18n(
                "INTERNAL_ERROR",
                "generic.operationFailed",
                format!("打开外部链接失败: {e}"),
            )),
        }
    }
}

#[cfg(any(windows, test))]
fn normalize_windows_shell_path(raw: &str) -> String {
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest.len() >= 4
            && rest.as_bytes()[..3].eq_ignore_ascii_case(b"UNC")
            && rest.as_bytes()[3] == b'\\'
        {
            format!(r"\\{}", &rest[4..])
        } else if rest.len() >= 2
            && rest.as_bytes()[0].is_ascii_alphabetic()
            && rest.as_bytes()[1] == b':'
        {
            rest.to_string()
        } else {
            raw.to_string()
        }
    } else {
        raw.to_string()
    };

    let mut normalized = stripped.replace('/', r"\");
    let bytes = normalized.as_bytes();
    let is_drive_root =
        bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !is_drive_root {
        while normalized.ends_with('\\') {
            let b = normalized.as_bytes();
            // 盘符根目录（如 `C:\`）必须保留末尾反斜杠，避免退化为相对路径 `C:`。
            if b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                break;
            }
            if normalized == r"\\" {
                break;
            }
            normalized.pop();
        }
    }
    normalized
}

#[cfg(any(not(windows), test))]
fn format_exit_code(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("exit code {c}"),
        None => "terminated by signal".to_string(),
    }
}

fn ensure_existing_directory(path: &Path) -> Result<(), AppError> {
    let meta = std::fs::metadata(path).map_err(|e| {
        collate_error(
            "INTERNAL_ERROR",
            "workspace.openDirFailed",
            &[("detail", &e.to_string())],
        )
    })?;
    if !meta.is_dir() {
        return Err(collate_error(
            "INTERNAL_ERROR",
            "workspace.openDirFailed",
            &[("detail", "not a directory")],
        ));
    }
    Ok(())
}

#[cfg(windows)]
mod win_shell {
    use super::{collate_error, normalize_windows_shell_path};
    use collate_core::error::AppError;
    use std::{
        ffi::{OsStr, OsString, c_int, c_void},
        os::windows::ffi::OsStrExt,
        path::Path,
        ptr,
    };

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;
    const SEE_MASK_NOASYNC: u32 = 0x0000_0100;
    const SEE_MASK_FLAG_NO_UI: u32 = 0x0000_0400;
    const SW_SHOWNORMAL: c_int = 1;

    // 布局与 Windows SDK `shellapi.h` / `windows-sys` 保持一致：x86 下 1 字节对齐，64 位下自然对齐。
    #[allow(dead_code)]
    #[cfg_attr(not(target_arch = "x86"), repr(C))]
    #[cfg_attr(target_arch = "x86", repr(C, packed(1)))]
    pub(super) struct ShellExecuteInfoW {
        cb_size: u32,
        f_mask: u32,
        hwnd: *mut c_void,
        lp_verb: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show: c_int,
        h_inst_app: *mut c_void,
        lp_id_list: *mut c_void,
        lp_class: *const u16,
        hkey_class: *mut c_void,
        dw_hot_key: u32,
        h_icon_or_monitor: *mut c_void,
        h_process: *mut c_void,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *const c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteExW(p_exec_info: *mut ShellExecuteInfoW) -> i32;
    }

    struct ComGuard;

    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }

    enum ComInit {
        Initialized(ComGuard),
        ChangedMode,
    }

    fn init_com_sta() -> Result<ComInit, AppError> {
        let hr = unsafe {
            CoInitializeEx(
                ptr::null(),
                COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
            )
        };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(ComInit::ChangedMode);
        }
        if hr < 0 {
            return Err(collate_error(
                "INTERNAL_ERROR",
                "workspace.openDirFailed",
                &[(
                    "detail",
                    &format!("CoInitializeEx failed (0x{:08x})", hr as u32),
                )],
            ));
        }
        Ok(ComInit::Initialized(ComGuard))
    }

    fn encode_wide_nul(raw: &OsStr) -> Result<Vec<u16>, AppError> {
        let mut wide: Vec<u16> = raw.encode_wide().collect();
        if wide.contains(&0) {
            return Err(collate_error(
                "INTERNAL_ERROR",
                "workspace.openDirFailed",
                &[("detail", "path contains NUL byte")],
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    fn execute_open_raw(target: &OsStr) -> Result<(), AppError> {
        let verb = encode_wide_nul(OsStr::new("open"))?;
        let file = encode_wide_nul(target)?;
        let mut info = ShellExecuteInfoW {
            cb_size: std::mem::size_of::<ShellExecuteInfoW>() as u32,
            f_mask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            hwnd: ptr::null_mut(),
            lp_verb: verb.as_ptr(),
            lp_file: file.as_ptr(),
            lp_parameters: ptr::null(),
            lp_directory: ptr::null(),
            n_show: SW_SHOWNORMAL,
            h_inst_app: ptr::null_mut(),
            lp_id_list: ptr::null_mut(),
            lp_class: ptr::null(),
            hkey_class: ptr::null_mut(),
            dw_hot_key: 0,
            h_icon_or_monitor: ptr::null_mut(),
            h_process: ptr::null_mut(),
        };

        let ok = unsafe { ShellExecuteExW(&raw mut info) };
        if ok != 0 {
            return Ok(());
        }
        // 必须在 CoUninitialize 之前读取 LastError，防止线程错误码被覆写。
        let last_err = std::io::Error::last_os_error();
        let detail = if last_err.raw_os_error().unwrap_or(0) != 0 {
            last_err.to_string()
        } else {
            let h_inst = info.h_inst_app;
            format!("ShellExecuteExW error {}", h_inst as usize)
        };
        Err(collate_error(
            "INTERNAL_ERROR",
            "workspace.openDirFailed",
            &[("detail", &detail)],
        ))
    }

    fn execute_open_sta(target: &OsStr) -> Result<(), AppError> {
        match init_com_sta()? {
            ComInit::Initialized(guard) => {
                let res = execute_open_raw(target);
                drop(guard);
                res
            }
            ComInit::ChangedMode => Err(collate_error(
                "INTERNAL_ERROR",
                "workspace.openDirFailed",
                &[("detail", "CoInitializeEx failed (RPC_E_CHANGED_MODE)")],
            )),
        }
    }

    fn open_target_sta(target: OsString) -> Result<(), AppError> {
        match init_com_sta()? {
            ComInit::Initialized(guard) => {
                let res = execute_open_raw(&target);
                drop(guard);
                res
            }
            ComInit::ChangedMode => {
                // 当前线程已按其他 COM 模型（如 MTA）初始化，切到干净的 STA 线程执行，避免 Shell 扩展失败。
                std::thread::spawn(move || execute_open_sta(&target))
                    .join()
                    .map_err(|_| {
                        collate_error(
                            "INTERNAL_ERROR",
                            "workspace.openDirFailed",
                            &[("detail", "shell worker thread panicked")],
                        )
                    })?
            }
        }
    }

    /// 通过 Win32 原生 `ShellExecuteExW`（参考 Electron `shell.openPath` / Chromium `ui/base/win/shell.cc`）
    /// 打开目录，避免 `explorer.exe` 在成功把请求委派给已有 Shell 进程后仍以退出码 `1` 退出导致误报失败。
    pub fn open_directory(path: &Path) -> Result<(), AppError> {
        let normalized = path
            .to_str()
            .map(normalize_windows_shell_path)
            .map(OsString::from)
            .unwrap_or_else(|| path.as_os_str().to_os_string());
        open_target_sta(normalized)
    }

    /// 复用原生 `ShellExecuteExW` 打开外部 http/https 链接，规避 `rundll32` 参数解析缺陷与安全软件误报。
    pub fn open_url(url: &str) -> Result<(), AppError> {
        open_target_sta(OsString::from(url))
    }
}

fn reveal_directory(path: &Path) -> Result<(), AppError> {
    ensure_existing_directory(path)?;
    #[cfg(windows)]
    {
        win_shell::open_directory(path)
    }
    #[cfg(not(windows))]
    {
        let status = {
            #[cfg(target_os = "macos")]
            {
                Command::new("open").arg(path).status()
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                Command::new("xdg-open").arg(path).status()
            }
        };
        match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(collate_error(
                "INTERNAL_ERROR",
                "workspace.openDirFailed",
                &[("detail", &format_exit_code(s.code()))],
            )),
            Err(e) => Err(collate_error(
                "INTERNAL_ERROR",
                "workspace.openDirFailed",
                &[("detail", &e.to_string())],
            )),
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_menu(app: &AppHandle) {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let build = || -> tauri::Result<Menu<tauri::Wry>> {
        let app_sub = Submenu::with_items(
            app,
            "Collate",
            true,
            &[
                &PredefinedMenuItem::about(app, Some(&desktop_t("menu.about")), None)?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::services(app, Some(&desktop_t("menu.services")))?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::hide(app, Some(&desktop_t("menu.hide")))?,
                &PredefinedMenuItem::hide_others(app, Some(&desktop_t("menu.hideOthers")))?,
                &PredefinedMenuItem::show_all(app, Some(&desktop_t("menu.unhide")))?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::quit(app, Some(&desktop_t("menu.quit")))?,
            ],
        )?;
        let new_window_item = MenuItem::with_id(
            app,
            MENU_NEW_WINDOW_ID,
            desktop_t("menu.newWindow"),
            true,
            Some("CmdOrCtrl+Shift+N"),
        )?;
        let file_sub = Submenu::with_items(
            app,
            desktop_t("menu.file"),
            true,
            &[
                &new_window_item,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::close_window(app, Some(&desktop_t("menu.closeWindow")))?,
            ],
        )?;
        let edit_sub = Submenu::with_items(
            app,
            desktop_t("menu.edit"),
            true,
            &[
                &PredefinedMenuItem::undo(app, Some(&desktop_t("menu.undo")))?,
                &PredefinedMenuItem::redo(app, Some(&desktop_t("menu.redo")))?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::cut(app, Some(&desktop_t("menu.cut")))?,
                &PredefinedMenuItem::copy(app, Some(&desktop_t("menu.copy")))?,
                &PredefinedMenuItem::paste(app, Some(&desktop_t("menu.paste")))?,
                &PredefinedMenuItem::select_all(app, Some(&desktop_t("menu.selectAll")))?,
            ],
        )?;
        let view_sub = Submenu::with_items(
            app,
            desktop_t("menu.view"),
            true,
            &[&PredefinedMenuItem::fullscreen(
                app,
                Some(&desktop_t("menu.toggleFullScreen")),
            )?],
        )?;
        let win_sub = Submenu::with_items(
            app,
            desktop_t("menu.window"),
            true,
            &[
                &PredefinedMenuItem::minimize(app, Some(&desktop_t("menu.minimize")))?,
                &PredefinedMenuItem::maximize(app, Some(&desktop_t("menu.zoom")))?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::close_window(app, Some(&desktop_t("menu.closeWindow")))?,
            ],
        )?;
        Menu::with_items(app, &[&app_sub, &file_sub, &edit_sub, &view_sub, &win_sub])
    };
    if let Ok(menu) = build() {
        let _ = app.set_menu(menu);
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_macos_menu(_app: &AppHandle) {}

#[cfg(target_os = "macos")]
mod macos_dock {
    use super::{desktop_t, spawn_new_empty_window};
    use objc2::{
        MainThreadMarker, MainThreadOnly, ffi,
        rc::Retained,
        runtime::{AnyObject, Imp, Sel},
        sel,
    };
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;
    use std::{cell::RefCell, sync::OnceLock};
    use tauri::AppHandle;

    static DOCK_APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

    thread_local! {
        // 缓存最近一次构造的 Dock 菜单，保证返回给 AppKit 的非拥有指针在菜单显示期间持续有效。
        static DOCK_MENU_CACHE: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    }

    unsafe extern "C-unwind" fn handle_dock_new_window(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(app) = DOCK_APP_HANDLE.get() {
                spawn_new_empty_window(app);
            }
        }));
    }

    unsafe extern "C-unwind" fn handle_dock_menu(
        this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> *mut AnyObject {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(mtm) = MainThreadMarker::new() else {
                return std::ptr::null_mut();
            };
            let title = NSString::from_str(&desktop_t("menu.newWindow"));
            let empty_key = NSString::from_str("");
            let menu = NSMenu::new(mtm);
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &title,
                    Some(sel!(collateDockNewWindow:)),
                    &empty_key,
                )
            };
            unsafe {
                item.setTarget(this.as_ref());
            }
            menu.addItem(&item);
            let ptr = Retained::as_ptr(&menu) as *mut AnyObject;
            DOCK_MENU_CACHE.with(|cache| {
                *cache.borrow_mut() = Some(menu);
            });
            ptr
        }))
        .unwrap_or(std::ptr::null_mut())
    }

    /// 在不替换 tao 原生 `AppDelegate` 的前提下，动态挂载 `applicationDockMenu:`，
    /// 使 macOS Dock 图标右键提供「新建窗口」入口（遵循 VS Code / Zed 范式）。
    pub fn install(app: &AppHandle) {
        let _ = DOCK_APP_HANDLE.set(app.clone());
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let ns_app = NSApplication::sharedApplication(mtm);
        let Some(delegate) = ns_app.delegate() else {
            return;
        };
        let delegate_ptr: *const AnyObject = Retained::as_ptr(&delegate).cast();
        unsafe {
            let cls = ffi::object_getClass(delegate_ptr) as *mut objc2::runtime::AnyClass;
            if cls.is_null() {
                return;
            }
            let action_imp: Imp = std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                unsafe extern "C-unwind" fn(),
            >(handle_dock_new_window);
            let menu_imp: Imp = std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
                unsafe extern "C-unwind" fn(),
            >(handle_dock_menu);
            let _ = ffi::class_addMethod(
                cls,
                sel!(collateDockNewWindow:),
                action_imp,
                c"v@:@".as_ptr(),
            );
            let _ =
                ffi::class_addMethod(cls, sel!(applicationDockMenu:), menu_imp, c"@@:@".as_ptr());
        }
    }
}

#[cfg(target_os = "macos")]
fn install_macos_dock_menu(app: &AppHandle) {
    macos_dock::install(app);
}

#[cfg(not(target_os = "macos"))]
fn install_macos_dock_menu(_app: &AppHandle) {}

#[cfg(target_os = "macos")]
fn configure_macos_titlebar(win: &WebviewWindow) {
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSTitlebarSeparatorStyle, NSToolbar, NSWindow, NSWindowToolbarStyle};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Ok(ptr) = win.ns_window() else { return };
    // 使用 AppKit 原生 UnifiedCompact 工具栏让系统托管红绿灯垂直居中与圆角同心度，
    // 避免 tao 的 trafficLightPosition 强改 NSTitlebarContainerView 高度导致偏移或挤压变形。
    let ns_window = unsafe { &*(ptr as *const NSWindow) };
    let toolbar = NSToolbar::init(NSToolbar::alloc(mtm));
    toolbar.setAllowsUserCustomization(false);
    toolbar.setAutosavesConfiguration(false);
    ns_window.setToolbar(Some(&toolbar));
    ns_window.setToolbarStyle(NSWindowToolbarStyle::UnifiedCompact);
    ns_window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
}

#[cfg(not(target_os = "macos"))]
fn configure_macos_titlebar(_win: &WebviewWindow) {}

#[cfg(windows)]
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: *mut core::ffi::c_void,
        attribute: u32,
        value: *const core::ffi::c_void,
        size: u32,
    ) -> i32;
}

#[cfg(windows)]
fn sync_window_border_color(win: &WebviewWindow, dark: bool, accent: &str) {
    const DWMWA_BORDER_COLOR: u32 = 34;
    let color: u32 = match (dark, accent) {
        (true, "macaron") => 0x00543a4a,
        (false, "macaron") => 0x00d9cbe0,
        (true, "pixel-lemon") => 0x0030383f,
        (false, "pixel-lemon") => 0x00161414,
        (true, _) => 0x003d312b,
        (false, _) => 0x00d5d9e0,
    };
    let Ok(hwnd) = win.hwnd() else { return };
    unsafe {
        DwmSetWindowAttribute(
            hwnd.0,
            DWMWA_BORDER_COLOR,
            std::ptr::addr_of!(color).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn sync_window_border_color(_win: &WebviewWindow, _dark: bool, _accent: &str) {}

fn resolve_shell_dark(shell: Option<&Value>) -> bool {
    shell.and_then(|v| v.get("theme")).and_then(Value::as_str) == Some("dark")
}

fn resolve_shell_accent(shell: Option<&Value>) -> &'static str {
    match shell.and_then(|v| v.get("accent")).and_then(Value::as_str) {
        Some("cyan") => "cyan",
        Some("cobalt") => "cobalt",
        Some("macaron") => "macaron",
        Some("pixel-lemon") => "pixel-lemon",
        _ => "copper",
    }
}

fn window_background_color(dark: bool, accent: &str) -> Color {
    match (dark, accent) {
        (true, "macaron") => Color(28, 22, 32, 255),
        (false, "macaron") => Color(255, 251, 253, 255),
        (true, "pixel-lemon") => Color(20, 20, 23, 255),
        (false, "pixel-lemon") => Color(250, 247, 238, 255),
        (true, _) => Color(13, 15, 18, 255),
        (false, _) => Color(255, 255, 255, 255),
    }
}

fn native_window_theme(dark: bool) -> Theme {
    if dark { Theme::Dark } else { Theme::Light }
}

fn sync_native_window_appearance(win: &WebviewWindow, dark: bool, accent: &str) {
    let theme = native_window_theme(dark);
    if win.theme().ok() != Some(theme) {
        let _ = win.set_theme(Some(theme));
    }
    let _ = win.set_background_color(Some(window_background_color(dark, accent)));
    sync_window_border_color(win, dark, accent);
}

fn focus_window(win: &WebviewWindow) {
    if win.is_minimized().unwrap_or(false) {
        let _ = win.unminimize();
    }
    let _ = win.show();
    let _ = win.set_focus();
}

fn sync_window_state(win: &WebviewWindow, state: &AppState) {
    let maximized = win.is_maximized().unwrap_or(false);
    let full_screen = win.is_fullscreen().unwrap_or(false);
    state
        .events
        .emit_window_state(win.label(), maximized, full_screen);
}

enum WindowLaunchMode {
    Restore(Option<String>),
    Empty,
}

fn lookup_workspace_name_sync(core: &CoreHandle, workspace_id: &str) -> Option<String> {
    let list = core.call_sync("workspace.list", json!({})).ok()?;
    list.as_array()?
        .iter()
        .find(|w| w.get("id").and_then(Value::as_str) == Some(workspace_id))
        .and_then(|w| w.get("displayName").and_then(Value::as_str))
        .map(String::from)
}

async fn lookup_workspace_name(core: &CoreHandle, workspace_id: &str) -> Option<String> {
    let list = core.call("workspace.list", json!({})).await.ok()?;
    list.as_array()?
        .iter()
        .find(|w| w.get("id").and_then(Value::as_str) == Some(workspace_id))
        .and_then(|w| w.get("displayName").and_then(Value::as_str))
        .map(String::from)
}

async fn save_last_closed_workspace(state: &Arc<AppState>, workspace_id: Option<&str>) {
    let _guard = state.settings_lock.lock().await;
    let existing = state
        .core
        .call("settings.get", json!({ "key": "shell" }))
        .await
        .ok();
    let updated = with_last_closed_workspace(existing.as_ref(), workspace_id);
    let _ = state
        .core
        .call("settings.set", json!({ "key": "shell", "value": updated }))
        .await;
}

fn create_workbench_window(
    app: &AppHandle,
    state: &Arc<AppState>,
    mode: WindowLaunchMode,
) -> Result<WebviewWindow, String> {
    let (dark, accent) = *state
        .shell_appearance
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let bg = window_background_color(dark, accent);

    let (mode_str, initial_workspace_id) = match mode {
        WindowLaunchMode::Restore(ws) => ("restore", ws),
        WindowLaunchMode::Empty => ("empty", None),
    };

    let anchor_label = state.windows.most_recent_window();
    let label = state.windows.next_window_label();
    state
        .windows
        .register(label.clone(), initial_workspace_id.clone());

    let ws_name = initial_workspace_id
        .as_deref()
        .and_then(|id| lookup_workspace_name_sync(&state.core, id));
    let title = format_window_title(ws_name.as_deref());

    let boot_json = json!({
        "platform": node_platform(),
        "systemLocale": state.system_locale.code(),
        "initialLocale": current_locale().code(),
        "initialTheme": if dark { "dark" } else { "light" },
        "initialAccent": accent,
        "windowLabel": label,
        "initialMode": mode_str,
        "initialWorkspaceId": initial_workspace_id,
    });
    let boot_script = format!("window.__COLLATE_BOOT__ = {boot_json};");

    let mut win_cfg = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or_else(|| "missing main window config".to_string())?;
    win_cfg.label = label.clone();
    win_cfg.title = title;

    let cascade_pos: Option<LogicalPosition<f64>> = if label != "main" {
        anchor_label
            .as_deref()
            .and_then(|anchor| app.get_webview_window(anchor))
            .and_then(|anchor_win| {
                let scale = anchor_win.scale_factor().ok().filter(|s| *s > 0.0)?;
                let pos = anchor_win.outer_position().ok()?;
                let logical: LogicalPosition<f64> = pos.to_logical(scale);
                Some(LogicalPosition::new(
                    logical.x + WINDOW_CASCADE_OFFSET_PX,
                    logical.y + WINDOW_CASCADE_OFFSET_PX,
                ))
            })
    } else {
        None
    };
    if cascade_pos.is_some() {
        win_cfg.center = false;
    }

    let initial_reveal_scheduled = Arc::new(AtomicBool::new(false));
    let reveal_flag = Arc::clone(&initial_reveal_scheduled);

    let mut builder = tauri::WebviewWindowBuilder::from_config(app, &win_cfg)
        .map_err(|e| e.to_string())?
        .theme(Some(native_window_theme(dark)))
        .background_color(bg)
        .initialization_script(&boot_script)
        .on_navigation(is_allowed_navigation)
        .on_page_load(move |window, payload| {
            if payload.event() != PageLoadEvent::Finished
                || payload.url().scheme() == "about"
                || reveal_flag.swap(true, Ordering::SeqCst)
            {
                return;
            }
            // 兜底：若前端首帧因脚本异常未能主动 show()，页面加载完成后短延时唤出窗口，
            // 避免 macOS / Windows 停留在“进程已起但无可见窗口”的状态。
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                let app = window.app_handle();
                let stopping = app.try_state::<Arc<AppState>>().is_some_and(|s| {
                    s.app_closing.load(Ordering::SeqCst)
                        || s.quitting.load(Ordering::SeqCst)
                        || s.windows.is_closing(window.label())
                });
                if stopping {
                    return;
                }
                let hidden = !window.is_visible().unwrap_or(false)
                    && !window.is_minimized().unwrap_or(false);
                if hidden {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            });
        });

    if let Some(pos) = cascade_pos {
        builder = builder.position(pos.x, pos.y);
    }

    let win = match builder.build() {
        Ok(win) => win,
        Err(err) => {
            state.windows.remove(&label);
            return Err(err.to_string());
        }
    };

    configure_macos_titlebar(&win);
    sync_native_window_appearance(&win, dark, accent);
    state
        .events
        .emit_workspaces_opened(state.windows.opened_workspaces());
    Ok(win)
}

fn spawn_new_empty_window(app: &AppHandle) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(state) = app_handle.try_state::<Arc<AppState>>() else {
            return;
        };
        if state.quitting.load(Ordering::SeqCst) || state.app_closing.load(Ordering::SeqCst) {
            return;
        }
        let _ = create_workbench_window(&app_handle, state.inner(), WindowLaunchMode::Empty);
    });
}

async fn flush_window_drafts(state: &Arc<AppState>, label: &str) -> bool {
    let flush_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel::<bool>();
    state.windows.set_pending_flush(
        label,
        PendingFlush {
            id: flush_id.clone(),
            tx,
        },
    );
    state.events.emit_flush_drafts(label, &flush_id);
    let saved = tokio::time::timeout(Duration::from_secs(15), rx)
        .await
        .ok()
        .and_then(|res| res.ok())
        .unwrap_or(false);
    state.windows.clear_pending_flush(label, Some(&flush_id));
    saved
}

async fn request_close_window(app: AppHandle, state: Arc<AppState>, label: String) {
    if state.quitting.load(Ordering::SeqCst)
        || state.app_closing.load(Ordering::SeqCst)
        || state.quit_in_progress.load(Ordering::SeqCst)
    {
        return;
    }

    // 若已是最后一个活跃窗口，直接走应用退出流程（macOS / Windows 统一：关完最后窗口即退出进程）。
    if state.windows.other_window_count(&label) == 0 {
        request_app_quit(app, state).await;
        return;
    }

    if !state.windows.try_begin_close(&label) {
        return;
    }

    // 并发兜底：若获取关闭锁瞬间另一窗口也已关闭，转为整应用退出。
    if state.windows.other_window_count(&label) == 0 {
        state.windows.abort_close(&label);
        request_app_quit(app, state).await;
        return;
    }

    let workspace_id = state.windows.workspace_of(&label);
    let Some(ws_id) = workspace_id else {
        // 空白窗口无工作空间与草稿，直接关闭且绝不覆盖 lastClosedWorkspaceId。
        state.windows.remove(&label);
        state
            .events
            .emit_workspaces_opened(state.windows.opened_workspaces());
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.destroy();
        }
        return;
    };

    if state.executor.has_active_tasks_for_workspace(&ws_id) {
        let cancel_and_close = desktop_t("dialogs.cancelAndCloseWindow");
        let continue_review = desktop_t("dialogs.continueReview");
        let desc = format!(
            "{}\n\n{}",
            desktop_t("dialogs.runningWindowTasksMessage"),
            desktop_t("dialogs.runningWindowTasksDetail")
        );
        let mut dialog = rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(desktop_t("dialogs.runningTasksTitle"))
            .set_description(desc)
            .set_buttons(rfd::MessageButtons::OkCancelCustom(
                cancel_and_close.clone(),
                continue_review,
            ));
        if let Some(win) = app.get_webview_window(&label) {
            dialog = dialog.set_parent(&win);
        }
        let answer = dialog.show().await;
        let confirmed = matches!(answer, rfd::MessageDialogResult::Ok)
            || matches!(&answer, rfd::MessageDialogResult::Custom(s) if s == &cancel_and_close);
        if !confirmed {
            state.windows.abort_close(&label);
            return;
        }
    }

    state.windows.set_closing(&label, true);
    state.events.emit_app_closing(&label, true, None);

    let saved = flush_window_drafts(&state, &label).await;
    if !saved {
        if state.windows.is_closing(&label) {
            let err = collate_error("UNSAVED_DRAFTS", "ipc.unsavedDrafts", &[]);
            state.events.emit_app_closing(&label, false, Some(err));
        }
        state.windows.abort_close(&label);
        return;
    }

    if !state.windows.is_closing(&label) {
        state.windows.abort_close(&label);
        return;
    }

    // 仅取消该窗口所属工作空间的模型任务，不干扰其他窗口正在进行的审查。
    let _ =
        tokio::time::timeout(CLOSE_DRAIN_TIMEOUT, state.executor.cancel_workspace(&ws_id)).await;

    // 记住最后一个关闭的工作空间。
    save_last_closed_workspace(&state, Some(&ws_id)).await;

    state.windows.remove(&label);
    state
        .events
        .emit_workspaces_opened(state.windows.opened_workspaces());
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.destroy();
    }

    // 若并发关闭导致此时已无任何存活窗口，补走应用退出避免 macOS 残留无窗进程。
    if state.windows.active_count() == 0 && !state.quitting.load(Ordering::SeqCst) {
        request_app_quit(app, state).await;
    }
}

async fn request_app_quit(app: AppHandle, state: Arc<AppState>) {
    if state.quitting.load(Ordering::SeqCst)
        || state.app_closing.load(Ordering::SeqCst)
        || state.quit_in_progress.swap(true, Ordering::SeqCst)
    {
        return;
    }

    let has_running_tasks =
        state.executor.has_active_tasks() || state.in_flight_api_tasks.load(Ordering::SeqCst) > 0;
    if has_running_tasks {
        let cancel_and_exit = desktop_t("dialogs.cancelAndExit");
        let continue_review = desktop_t("dialogs.continueReview");
        let desc = format!(
            "{}\n\n{}",
            desktop_t("dialogs.runningTasksMessage"),
            desktop_t("dialogs.runningTasksDetail")
        );
        let answer = rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(desktop_t("dialogs.runningTasksTitle"))
            .set_description(desc)
            .set_buttons(rfd::MessageButtons::OkCancelCustom(
                cancel_and_exit.clone(),
                continue_review,
            ))
            .show()
            .await;
        let confirmed = matches!(answer, rfd::MessageDialogResult::Ok)
            || matches!(&answer, rfd::MessageDialogResult::Custom(s) if s == &cancel_and_exit);
        if !confirmed {
            state.quit_in_progress.store(false, Ordering::SeqCst);
            return;
        }
    }

    // 在销毁前快照「最后一个关闭/最近活跃的非空工作空间」；若全是空白窗口则不覆盖历史记录。
    let last_non_empty_ws = state.windows.most_recent_non_empty_workspace();
    let all_labels = state.windows.all_labels();
    let flush_targets = state.windows.non_empty_labels();

    state.app_closing.store(true, Ordering::SeqCst);
    state.windows.set_all_closing(true);
    for label in &all_labels {
        state.events.emit_app_closing(label, true, None);
    }

    // 并行等待所有非空窗口草稿落盘；任一失败或用户点「保持打开」则中止退出。
    let mut flush_handles = Vec::with_capacity(flush_targets.len());
    for label in flush_targets {
        let state_c = Arc::clone(&state);
        flush_handles.push(tokio::spawn(async move {
            flush_window_drafts(&state_c, &label).await
        }));
    }
    let mut all_saved = true;
    for handle in flush_handles {
        let ok = handle.await.unwrap_or(false);
        if !ok {
            all_saved = false;
        }
    }

    if !all_saved {
        if state.app_closing.load(Ordering::SeqCst) {
            state.app_closing.store(false, Ordering::SeqCst);
            state.windows.set_all_closing(false);
            state.executor.resume_accepting();
            let err = collate_error("UNSAVED_DRAFTS", "ipc.unsavedDrafts", &[]);
            for label in &all_labels {
                state
                    .events
                    .emit_app_closing(label, false, Some(err.clone()));
            }
        }
        state.quit_in_progress.store(false, Ordering::SeqCst);
        return;
    }

    if !state.app_closing.load(Ordering::SeqCst) {
        state.quit_in_progress.store(false, Ordering::SeqCst);
        return;
    }

    if let Some(ref ws_id) = last_non_empty_ws {
        save_last_closed_workspace(&state, Some(ws_id)).await;
    }

    // 确认退出后带上限等待任务取消与写操作排空，防止长 Git 操作导致窗口永久无法关闭。
    let _ = tokio::time::timeout(CLOSE_DRAIN_TIMEOUT, async {
        state.executor.cancel_all().await;
        state.wait_api_drained().await;
    })
    .await;
    let _ = tokio::time::timeout(CLOSE_DRAIN_TIMEOUT, state.wait_writes_drained()).await;
    state.quitting.store(true, Ordering::SeqCst);

    for win in app.webview_windows().values() {
        let _ = win.destroy();
    }
    app.exit(0);
}

async fn claim_and_apply_workspace(
    app: &AppHandle,
    state: &Arc<AppState>,
    window: &WebviewWindow,
    workspace_id: Option<&str>,
) -> (bool, bool) {
    let caller_label = window.label().to_string();
    match state.windows.claim_workspace(&caller_label, workspace_id) {
        ClaimOutcome::FocusedExisting {
            target_label,
            should_close_caller,
        } => {
            if let Some(target_win) = app.get_webview_window(&target_label) {
                focus_window(&target_win);
            }
            if should_close_caller {
                state.windows.remove(&caller_label);
                state
                    .events
                    .emit_workspaces_opened(state.windows.opened_workspaces());
                let app_c = app.clone();
                let caller_c = caller_label.clone();
                // 稍作让步确保当前 RPC 响应顺利返回给渲染层，再销毁多余空白窗口。
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let app_inner = app_c.clone();
                    let _ = app_c.run_on_main_thread(move || {
                        if let Some(win) = app_inner.get_webview_window(&caller_c) {
                            let _ = win.destroy();
                        }
                    });
                });
            }
            (true, should_close_caller)
        }
        ClaimOutcome::Claimed => {
            if let Some(ws_id) = workspace_id.filter(|s| !s.is_empty()) {
                let name = lookup_workspace_name(&state.core, ws_id).await;
                let _ = window.set_title(&format_window_title(name.as_deref()));
                // 仅单窗口模式下同步更新崩溃兜底记录；多窗口模式下严格以关闭顺序为准。
                if state.windows.active_count() <= 1 {
                    save_last_closed_workspace(state, Some(ws_id)).await;
                }
            }
            state
                .events
                .emit_workspaces_opened(state.windows.opened_workspaces());
            (false, false)
        }
        ClaimOutcome::Cleared => {
            let _ = window.set_title(&format_window_title(None));
            state
                .events
                .emit_workspaces_opened(state.windows.opened_workspaces());
            (false, false)
        }
    }
}

fn validate_setting_key(key: &str) -> Result<(), AppError> {
    if ALLOWED_SETTING_KEYS.contains(&key) {
        Ok(())
    } else {
        Err(collate_error("FORBIDDEN_IPC", "settings.forbiddenKey", &[]))
    }
}

fn require_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, AppError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))
}

async fn dispatch_rpc(
    method: &str,
    params: Value,
    app: &AppHandle,
    window: &WebviewWindow,
    state: &Arc<AppState>,
) -> Result<Value, AppError> {
    if !allowed_methods().contains(method) {
        return Err(collate_error("FORBIDDEN_IPC", "ipc.forbiddenWindow", &[]));
    }
    if !params.is_object() {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "generic.invalidArgument",
            &[],
        ));
    }

    let caller_label = window.label();
    if (state.quitting.load(Ordering::SeqCst)
        || state.app_closing.load(Ordering::SeqCst)
        || state.windows.is_closing(caller_label))
        && (is_write_method(method) || is_api_task_method(method))
        && !matches!(method, "messages.save" | "settings.set")
    {
        return Err(collate_error("CLOSING", "ipc.closing", &[]));
    }

    let _write_guard = if is_write_method(method) {
        Some(InFlightGuard::acquire(
            &state.in_flight_writes,
            &state.writes_drained,
        ))
    } else {
        None
    };
    let _api_guard = if is_api_task_method(method) {
        Some(InFlightGuard::acquire(
            &state.in_flight_api_tasks,
            &state.api_drained,
        ))
    } else {
        None
    };

    match method {
        "app.keepOpen" => {
            if state.app_closing.load(Ordering::SeqCst) {
                state.app_closing.store(false, Ordering::SeqCst);
                state.quit_in_progress.store(false, Ordering::SeqCst);
                state.windows.set_all_closing(false);
                state.executor.resume_accepting();
                for label in state.windows.all_labels() {
                    state.events.emit_app_closing(&label, false, None);
                }
            } else {
                state.windows.abort_close(caller_label);
                state.events.emit_app_closing(caller_label, false, None);
            }
            Ok(Value::Null)
        }
        "app.flushComplete" => {
            let id = require_str(&params, "id")?;
            let ok = params
                .get("ok")
                .and_then(Value::as_bool)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
            state.windows.resolve_flush(caller_label, id, ok);
            Ok(Value::Null)
        }
        "app.copy" => {
            let text = require_str(&params, "text")?.to_string();
            if text.len() > 1024 * 1024 {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "generic.invalidArgument",
                    &[],
                ));
            }
            tokio::task::spawn_blocking(move || {
                let mut cb = arboard::Clipboard::new().map_err(|e| {
                    AppError::i18n(
                        "INTERNAL_ERROR",
                        "generic.operationFailed",
                        format!("剪贴板初始化失败: {e}"),
                    )
                })?;
                cb.set_text(text).map_err(|e| {
                    AppError::i18n(
                        "INTERNAL_ERROR",
                        "generic.operationFailed",
                        format!("写入剪贴板失败: {e}"),
                    )
                })
            })
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;
            Ok(Value::Null)
        }
        "app.openExternal" => {
            let url = require_str(&params, "url")?.to_string();
            tokio::task::spawn_blocking(move || open_external_url(&url))
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;
            Ok(Value::Null)
        }
        "app.checkUpdates" => {
            let feed = updates::release_feed();
            updates::check_updates(
                feed.as_deref(),
                env!("CARGO_PKG_VERSION"),
                node_platform(),
                node_arch(),
            )
            .await
        }
        "app.previewSound" => {
            let raw = require_str(&params, "cue")?;
            let cue = SoundCue::parse(raw)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
            state.sound.preview(cue);
            Ok(Value::Null)
        }
        "window.minimize" => {
            let _ = window.minimize();
            Ok(Value::Null)
        }
        "window.toggleMaximize" => {
            if window.is_maximized().unwrap_or(false) {
                let _ = window.unmaximize();
            } else {
                let _ = window.maximize();
            }
            Ok(json!(window.is_maximized().unwrap_or(false)))
        }
        "window.close" => {
            let app_clone = app.clone();
            let state_clone = Arc::clone(state);
            let label = caller_label.to_string();
            tauri::async_runtime::spawn(async move {
                request_close_window(app_clone, state_clone, label).await;
            });
            Ok(Value::Null)
        }
        "window.state" => {
            let maximized = window.is_maximized().unwrap_or(false);
            let full_screen = window.is_fullscreen().unwrap_or(false);
            Ok(json!({ "maximized": maximized, "fullScreen": full_screen }))
        }
        "workspace.open" => {
            let title = desktop_t("dialogs.addWorkspaceTitle");
            let picked = rfd::AsyncFileDialog::new()
                .set_title(title)
                .set_parent(window)
                .pick_folder()
                .await;
            let Some(folder) = picked else {
                return Ok(Value::Null);
            };
            let path = folder.path().to_string_lossy().to_string();
            let mut result = state
                .core
                .call("workspace.open", json!({ "path": path }))
                .await?;
            state.events.emit_workspaces_changed();
            if let Some(ws_id) = result
                .get("workspaceId")
                .and_then(Value::as_str)
                .map(String::from)
            {
                let (focused_existing, closed_current) =
                    claim_and_apply_workspace(app, state, window, Some(&ws_id)).await;
                if let Some(obj) = result.as_object_mut() {
                    obj.insert("focusedExisting".to_string(), json!(focused_existing));
                    obj.insert("closedCurrentWindow".to_string(), json!(closed_current));
                }
            }
            Ok(result)
        }
        "workspace.activate" => {
            let raw_id = params.get("workspaceId");
            let target_id = match raw_id {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                Some(_) => {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }
            };
            if let Some(ref ws_id) = target_id {
                // 校验工作空间存在且未遗忘。
                let list = state.core.call("workspace.list", json!({})).await?;
                let exists = list.as_array().is_some_and(|arr| {
                    arr.iter().any(|w| {
                        w.get("id").and_then(Value::as_str) == Some(ws_id.as_str())
                            && w.get("forgotten").and_then(Value::as_bool) != Some(true)
                    })
                });
                if !exists {
                    return Err(collate_error("INVALID_ARGUMENT", "workspace.notFound", &[]));
                }
            }
            let (focused_existing, closed_current) =
                claim_and_apply_workspace(app, state, window, target_id.as_deref()).await;
            Ok(json!({
                "workspaceId": target_id,
                "focusedExisting": focused_existing,
                "closedCurrentWindow": closed_current,
            }))
        }
        "workspace.opened" => Ok(json!(state.windows.opened_workspaces())),
        "workspace.forget" => {
            let workspace_id = require_str(&params, "workspaceId")?.to_string();
            let res = state.core.call("workspace.forget", params).await?;
            let affected = state.windows.release_workspace(&workspace_id);
            for label in affected {
                if let Some(win) = app.get_webview_window(&label) {
                    let _ = win.set_title(&format_window_title(None));
                }
            }
            // 若「上次关闭的工作空间」恰好被遗忘，一并清空。
            {
                let _guard = state.settings_lock.lock().await;
                if let Ok(shell) = state
                    .core
                    .call("settings.get", json!({ "key": "shell" }))
                    .await
                {
                    let matches_last = shell.get("lastClosedWorkspaceId").and_then(Value::as_str)
                        == Some(workspace_id.as_str())
                        || shell.get("activeId").and_then(Value::as_str)
                            == Some(workspace_id.as_str());
                    if matches_last {
                        let cleaned = with_last_closed_workspace(Some(&shell), None);
                        let _ = state
                            .core
                            .call("settings.set", json!({ "key": "shell", "value": cleaned }))
                            .await;
                    }
                }
            }
            state.events.emit_workspaces_changed();
            state
                .events
                .emit_workspaces_opened(state.windows.opened_workspaces());
            Ok(res)
        }
        "workspace.pin" => {
            let res = state.core.call("workspace.pin", params).await?;
            state.events.emit_workspaces_changed();
            Ok(res)
        }
        "workspace.setTrust" => {
            let workspace_id = require_str(&params, "workspaceId")?.to_string();
            let trusted = params
                .get("trusted")
                .and_then(Value::as_bool)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
            let repos = state
                .core
                .call("repository.list", json!({ "workspaceId": workspace_id }))
                .await?;
            let mut count = 0usize;
            if let Some(arr) = repos.as_array() {
                for repo in arr {
                    let Some(identity) = repo
                        .get("commonDirectoryIdentity")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if trusted {
                        let display = repo
                            .get("rootDisplayPath")
                            .and_then(Value::as_str)
                            .unwrap_or(identity);
                        state
                            .core
                            .call(
                                "trust.add",
                                json!({
                                    "commonDirIdentity": identity,
                                    "displayPath": display,
                                    "source": "desktop"
                                }),
                            )
                            .await?;
                    } else {
                        state
                            .core
                            .call("trust.revoke", json!({ "commonDirIdentity": identity }))
                            .await?;
                    }
                    count += 1;
                }
            }
            Ok(json!({ "trusted": trusted, "repoCount": count }))
        }
        "trust.list" => state.core.call("trust.list", params).await,
        "cli.status" => {
            let status = tokio::task::spawn_blocking(cli_install::cli_status)
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?;
            serde_json::to_value(status).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "cli.install" => {
            let status = tokio::task::spawn_blocking(cli_install::cli_install)
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;
            serde_json::to_value(status).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "cli.uninstall" => {
            let status = tokio::task::spawn_blocking(cli_install::cli_uninstall)
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;
            serde_json::to_value(status).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "workspace.reveal" => {
            let workspace_id = require_str(&params, "workspaceId")?;
            let list = state.core.call("workspace.list", json!({})).await?;
            let target = list
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|w| w.get("id").and_then(Value::as_str) == Some(workspace_id))
                })
                .and_then(|w| w.get("rootDisplayPath").and_then(Value::as_str))
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "workspace.notFound", &[]))?
                .to_string();
            tokio::task::spawn_blocking(move || reveal_directory(Path::new(&target)))
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;
            Ok(Value::Null)
        }
        "repository.tree" => {
            let saved = state
                .core
                .call("settings.get", json!({ "key": "exclusions" }))
                .await
                .ok();
            let exclusions: Value = saved
                .filter(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
                .unwrap_or_else(|| json!(DEFAULT_EXCLUSIONS));
            let mut forwarded = params;
            if let Some(obj) = forwarded.as_object_mut() {
                obj.insert("exclusions".to_string(), exclusions);
            }
            state.core.call("repository.tree", forwarded).await
        }
        "git.configure" => {
            let mode = require_str(&params, "mode")?;
            let cap = match mode {
                "recheck" => {
                    let path = state
                        .core
                        .call("settings.get", json!({ "key": "gitPath" }))
                        .await?;
                    state
                        .core
                        .call("git.configure", json!({ "path": path }))
                        .await?
                }
                "auto" => {
                    state
                        .core
                        .call("git.configure", json!({ "path": null }))
                        .await?
                }
                "choose" => {
                    let title = desktop_t("dialogs.chooseGitTitle");
                    let picked = rfd::AsyncFileDialog::new()
                        .set_title(title)
                        .set_parent(window)
                        .pick_file()
                        .await;
                    match picked {
                        None => state.core.call("app.capabilities", json!({})).await?,
                        Some(file) => {
                            let path = file.path().to_string_lossy().to_string();
                            state
                                .core
                                .call("git.configure", json!({ "path": path }))
                                .await?
                        }
                    }
                }
                _ => {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }
            };
            state
                .events
                .emit_settings_changed("capabilities", cap.clone());
            Ok(cap)
        }
        "settings.get" => {
            let key = require_str(&params, "key")?;
            validate_setting_key(key)?;
            state.core.call("settings.get", params).await
        }
        "settings.set" => {
            let key = require_str(&params, "key")?.to_string();
            validate_setting_key(&key)?;
            let val = params.get("value").cloned().unwrap_or(Value::Null);
            if key == "consistencyMode" {
                let s = val.as_str().unwrap_or("");
                if !matches!(s, "normal-verify" | "unresolved") {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "settings.invalidConsistencyMode",
                        &[],
                    ));
                }
            }
            if key == "exclusions" {
                let valid = val.as_array().is_some_and(|arr| {
                    arr.len() <= 100
                        && arr.iter().all(|item| {
                            item.as_str()
                                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 200)
                        })
                });
                if !valid {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "settings.invalidExclusions",
                        &[],
                    ));
                }
            }
            if val.to_string().len() > 256 * 1024 {
                return Err(collate_error(
                    "CONTENT_LIMIT",
                    "settings.payloadTooLarge",
                    &[],
                ));
            }

            let _guard = state.settings_lock.lock().await;
            let value_to_store = if key == "shell" {
                let existing = state
                    .core
                    .call("settings.get", json!({ "key": "shell" }))
                    .await
                    .ok();
                merge_shell_setting(existing.as_ref(), &val)
            } else if key == "workspaceUi" {
                let existing = state
                    .core
                    .call("settings.get", json!({ "key": "workspaceUi" }))
                    .await
                    .ok();
                merge_workspace_ui_setting(existing.as_ref(), &val)
            } else {
                val.clone()
            };

            let result = state
                .core
                .call(
                    "settings.set",
                    json!({ "key": key, "value": value_to_store }),
                )
                .await?;

            if key == "shell"
                && let Some(obj) = value_to_store.as_object()
            {
                let loc = resolve_locale_preference(
                    obj.get("locale").and_then(Value::as_str),
                    state.system_locale,
                );
                let ai_pref =
                    parse_ai_language_preference(obj.get("aiLanguage").and_then(Value::as_str));
                set_desktop_locale(loc, ai_pref);
                apply_macos_menu(app);
                let dark = resolve_shell_dark(Some(&value_to_store));
                let accent = resolve_shell_accent(Some(&value_to_store));
                *state
                    .shell_appearance
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = (dark, accent);
                for win in app.webview_windows().values() {
                    sync_native_window_appearance(win, dark, accent);
                }
                state
                    .sound
                    .set_enabled(resolve_shell_sound_enabled(Some(&value_to_store)));
                state.events.emit_settings_changed("shell", value_to_store);
            } else if matches!(key.as_str(), "exclusions" | "consistencyMode") {
                state.events.emit_settings_changed(&key, value_to_store);
            }
            Ok(result)
        }
        "messages.save" => {
            let workspace_id = require_str(&params, "workspaceId")?.to_string();
            let repo_id = require_str(&params, "repoId")?.to_string();
            let snapshots = state
                .core
                .call(
                    "snapshot.captureBatch",
                    json!({
                        "workspaceId": workspace_id,
                        "repositories": [{ "repoId": repo_id }],
                    }),
                )
                .await?;
            let snapshot_id = snapshots
                .as_array()
                .and_then(|a| a.first())
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .to_string();
            let mut forwarded = params;
            if let Some(obj) = forwarded.as_object_mut() {
                obj.insert("snapshotId".to_string(), json!(snapshot_id));
            }
            state.core.call("messages.saveDraft", forwarded).await
        }
        "messages.generate" => state.executor.message(params).await,
        "messages.cancel" => {
            let request_id = require_str(&params, "requestId")?;
            Ok(json!(state.executor.cancel_message(request_id)))
        }
        "reviews.start" => state.executor.start(params),
        "reviews.startBatch" => state.executor.start_batch(params),
        "reviews.resume" => state.executor.resume(params).await,
        "reviews.skip" => {
            let workspace_id = require_str(&params, "workspaceId")?.to_string();
            if params
                .get("repositories")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|r| r.get("indexFile").is_some_and(|v| !v.is_null()))
                })
            {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "generic.invalidArgument",
                    &[],
                ));
            }
            let snapshots = state.core.call("snapshot.captureBatch", params).await?;
            let snapshot_ids: Vec<Value> = snapshots
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.get("id").cloned())
                .collect();
            state
                .core
                .call(
                    "reviews.skip",
                    json!({ "workspaceId": workspace_id, "snapshotIds": snapshot_ids }),
                )
                .await
        }
        "reviews.tasks" => {
            let workspace_id = require_str(&params, "workspaceId")?;
            state.executor.tasks(workspace_id).await
        }
        "reviews.cancel" => {
            let task_id = require_str(&params, "taskId")?;
            state.executor.cancel(task_id).await;
            Ok(Value::Null)
        }
        "rules.infer" => {
            state
                .executor
                .infer(params, state.windows.workspace_of(caller_label))
                .await
        }
        "diagrams.repair" => {
            state
                .executor
                .repair_diagram(params, state.windows.workspace_of(caller_label))
                .await
        }
        "reports.export" => {
            let report = state.core.call("reports.get", params).await?;
            let created = report
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("review");
            let date_part: String = created.chars().take(10).collect();
            let markdown = report
                .get("rawMarkdown")
                .and_then(Value::as_str)
                .unwrap_or("");
            let title = desktop_t("dialogs.exportMarkdownTitle");
            let picked = rfd::AsyncFileDialog::new()
                .set_title(title)
                .set_parent(window)
                .set_file_name(format!("Collate-review-{date_part}.md"))
                .add_filter("Markdown", &["md"])
                .save_file()
                .await;
            let Some(file) = picked else {
                return Ok(json!(false));
            };
            let target_path = file.path().to_path_buf();
            let bytes = markdown.as_bytes().to_vec();
            tokio::task::spawn_blocking(move || std::fs::write(&target_path, &bytes))
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .map_err(|e| {
                    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                })?;
            Ok(json!(true))
        }
        "profiles.list" => state.credentials.list().await,
        "profiles.save" => {
            let res = state.credentials.save(params).await?;
            state.events.emit_profiles_changed();
            Ok(res)
        }
        "profiles.disable" => {
            let id = require_str(&params, "id")?;
            let res = state.credentials.disable(id).await?;
            state.events.emit_profiles_changed();
            Ok(res)
        }
        "profiles.test" => {
            state
                .executor
                .test_profile(params, state.windows.workspace_of(caller_label))
                .await
        }
        "profiles.fetchModels" => {
            let models = state
                .executor
                .list_models(params, state.windows.workspace_of(caller_label))
                .await?;
            serde_json::to_value(models).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "commits.submit" => {
            commits::submit_commits(&state.core, &params, |workspace_id| {
                state
                    .events
                    .emit_repository_invalidated_workspace(workspace_id);
            })
            .await
        }
        "skills.list" => {
            let list = state.skills.list_async().await?;
            serde_json::to_value(list).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.marketplaceList" => {
            let mode = MarketplaceListMode::parse_opt(params.get("mode").and_then(Value::as_str))?;
            let catalog = state.marketplace.list(mode).await?;
            serde_json::to_value(catalog).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.marketplaceInstall" => {
            let item_id = require_str(&params, "itemId")?;
            let git_bin = state.core.git_executable();
            let skill = state
                .marketplace
                .install_item(item_id, &state.skills, git_bin.as_deref())
                .await?;
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.import" => {
            let source = require_str(&params, "source")?;
            let skill = if source == "folder" || source == "zip" {
                let title = if source == "folder" {
                    desktop_t("dialogs.chooseSkillFolderTitle")
                } else {
                    desktop_t("dialogs.chooseSkillZipTitle")
                };
                let picked = if source == "folder" {
                    rfd::AsyncFileDialog::new()
                        .set_title(title)
                        .set_parent(window)
                        .pick_folder()
                        .await
                } else {
                    let filter_name = desktop_t("dialogs.zipFilterName");
                    rfd::AsyncFileDialog::new()
                        .set_title(title)
                        .set_parent(window)
                        .add_filter(filter_name, &["zip"])
                        .pick_file()
                        .await
                };
                let Some(handle) = picked else {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "skills.importCancelled",
                        &[],
                    ));
                };
                let path = handle.path().to_string_lossy().to_string();
                state
                    .skills
                    .import_with_git(source, Some(&path), None, None, None)
                    .await?
            } else {
                let url = params.get("url").and_then(Value::as_str);
                let subpath = params.get("subpath").and_then(Value::as_str);
                let git_bin = state.core.git_executable();
                state
                    .skills
                    .import_with_git(source, None, url, subpath, git_bin.as_deref())
                    .await?
            };
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.create" => {
            let name = require_str(&params, "name")?;
            let description = require_str(&params, "description")?;
            let content = require_str(&params, "content")?;
            let skill = state
                .skills
                .create_async(name, description, content)
                .await?;
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.read" => {
            let id = require_str(&params, "skillId")?;
            state.skills.read_async(id).await
        }
        "skills.update" => {
            let id = require_str(&params, "skillId")?;
            let name = params.get("name").and_then(Value::as_str);
            let description = params.get("description").and_then(Value::as_str);
            let content = params.get("content").and_then(Value::as_str);
            let reset_meta = params
                .get("resetMeta")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let skill = state
                .skills
                .update_async(id, name, description, content, reset_meta)
                .await?;
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.pull" => {
            let id = require_str(&params, "skillId")?;
            let git_bin = state.core.git_executable();
            let catalog_lookup = match state.skills.catalog_id_for_async(id).await {
                Some(cid) => state.marketplace.lookup_item_pull_caps_async(&cid).await,
                None => collate_engine::skills::CatalogPullLookup::Unavailable,
            };
            let skill = state
                .skills
                .pull_with_git_and_catalog(id, git_bin.as_deref(), catalog_lookup)
                .await?;
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        "skills.remove" => {
            let id = require_str(&params, "skillId")?;
            state.skills.remove_async(id).await?;
            state.events.emit_skills_changed();
            Ok(Value::Null)
        }
        "skills.toggle" => {
            let id = require_str(&params, "skillId")?;
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
            let skill = state.skills.toggle_async(id, enabled).await?;
            state.events.emit_skills_changed();
            serde_json::to_value(skill).map_err(|e| {
                AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string())
            })
        }
        _ => state.core.call(method, params).await,
    }
}

#[tauri::command]
async fn collate_rpc(
    method: String,
    params: Option<Value>,
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    let payload = params.unwrap_or_else(|| json!({}));
    match dispatch_rpc(&method, payload, &app, &window, state.inner()).await {
        Ok(result) => Ok(json!({ "ok": true, "result": result })),
        Err(error) => Ok(json!({ "ok": false, "error": error })),
    }
}

fn is_allowed_navigation(url: &Url) -> bool {
    if matches!(url.scheme(), "tauri" | "about") {
        return true;
    }
    if url.scheme() == "http" && url.host_str() == Some("tauri.localhost") {
        return true;
    }
    #[cfg(debug_assertions)]
    if url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        && url.port() == Some(5173)
    {
        return true;
    }
    false
}

#[cfg(target_os = "macos")]
fn handle_macos_reopen(app: &AppHandle, has_visible_windows: bool) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    if state.quitting.load(Ordering::SeqCst) || state.app_closing.load(Ordering::SeqCst) {
        return;
    }
    let target_label = state.windows.most_recent_window();
    if let Some(label) = target_label
        && let Some(win) = app.get_webview_window(&label)
    {
        let minimized = win.is_minimized().unwrap_or(false);
        if !has_visible_windows || minimized {
            focus_window(&win);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // 再次启动软件图标（Windows/Linux 双击快捷方式，或 macOS `open -n`）时新开空白窗口。
            spawn_new_empty_window(app);
        }))
        .invoke_handler(tauri::generate_handler![collate_rpc])
        .on_menu_event(|app, event| {
            #[cfg(target_os = "macos")]
            if event.id().as_ref() == MENU_NEW_WINDOW_ID {
                spawn_new_empty_window(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        })
        .on_window_event(|window, event| {
            let app = window.app_handle();
            let Some(state) = app.try_state::<Arc<AppState>>() else {
                return;
            };
            let label = window.label();
            if !state.windows.contains(label) {
                return;
            }
            match event {
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(win) = app.get_webview_window(label) {
                        sync_window_state(&win, state.inner());
                    }
                }
                WindowEvent::Focused(true) => {
                    state.windows.touch_focus(label);
                    state.events.emit_repository_invalidated_window(label);
                }
                WindowEvent::CloseRequested { api, .. }
                    if !state.quitting.load(Ordering::SeqCst) =>
                {
                    api.prevent_close();
                    let app_clone = app.clone();
                    let state_clone = Arc::clone(state.inner());
                    let label_owned = label.to_string();
                    tauri::async_runtime::spawn(async move {
                        request_close_window(app_clone, state_clone, label_owned).await;
                    });
                }
                WindowEvent::Destroyed if state.windows.remove(label).is_some() => {
                    state
                        .events
                        .emit_workspaces_opened(state.windows.opened_workspaces());
                }
                _ => {}
            }
        })
        .setup(|app| {
            let handle = app.handle();
            let data_root = resolve_data_root(handle)?;
            std::fs::create_dir_all(&data_root)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&data_root, std::fs::Permissions::from_mode(0o700));
            }
            let core = CoreHandle::open(&data_root).map_err(|e| e.message)?;

            let system_locale = resolve_system_locale();
            let saved_shell = core
                .call_sync("settings.get", json!({ "key": "shell" }))
                .ok();
            let initial_locale = resolve_locale_preference(
                saved_shell
                    .as_ref()
                    .and_then(|v| v.get("locale"))
                    .and_then(Value::as_str),
                system_locale,
            );
            let ai_pref = parse_ai_language_preference(
                saved_shell
                    .as_ref()
                    .and_then(|v| v.get("aiLanguage"))
                    .and_then(Value::as_str),
            );
            set_desktop_locale(initial_locale, ai_pref);
            apply_macos_menu(handle);
            install_macos_dock_menu(handle);

            let workspaces_list = core
                .call_sync("workspace.list", json!({}))
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let initial_workspace_id =
                resolve_initial_workspace_id(saved_shell.as_ref(), &workspaces_list);

            let vault = CredentialVault::new(data_root.join("secrets"));
            let credentials = Arc::new(ProfileCredentialService::new(core.clone(), vault));
            let skills = Arc::new(SkillStore::new(data_root.clone()));
            let marketplace = Arc::new(SkillMarketplace::new(data_root, env!("CARGO_PKG_VERSION")));
            let windows = Arc::new(WindowRegistry::new());
            let events = Arc::new(EventBus {
                app: handle.clone(),
                windows: Arc::clone(&windows),
                session_id: Uuid::new_v4().to_string(),
            });

            let sound = Arc::new(SoundService::new_native(
                handle.clone(),
                resolve_shell_sound_enabled(saved_shell.as_ref()),
            ));
            let events_review = Arc::clone(&events);
            let events_stream = Arc::clone(&events);
            let executor = Arc::new(
                Executor::new(
                    core.clone(),
                    Arc::clone(&credentials),
                    Arc::clone(&skills),
                    Arc::new(move |task| {
                        events_review.emit_review_updated(task);
                    }),
                    Arc::new(move |ev| {
                        events_stream.emit_message_stream(ev);
                    }),
                )
                .with_lifecycle_observer(Arc::clone(&sound)),
            );

            let initial_dark = resolve_shell_dark(saved_shell.as_ref());
            let initial_accent = resolve_shell_accent(saved_shell.as_ref());
            let state = Arc::new(AppState {
                core,
                credentials,
                skills,
                marketplace,
                executor,
                sound,
                windows,
                events,
                system_locale,
                shell_appearance: std::sync::Mutex::new((initial_dark, initial_accent)),
                app_closing: AtomicBool::new(false),
                quitting: AtomicBool::new(false),
                quit_in_progress: AtomicBool::new(false),
                settings_lock: tokio::sync::Mutex::new(()),
                in_flight_writes: Arc::new(AtomicUsize::new(0)),
                writes_drained: Arc::new(Notify::new()),
                in_flight_api_tasks: Arc::new(AtomicUsize::new(0)),
                api_drained: Arc::new(Notify::new()),
            });
            // 启动前异步触发孤儿密文清理，避免阻断窗口创建。
            let gc_state = Arc::clone(&state);
            tauri::async_runtime::spawn(async move {
                let _ = gc_state.credentials.gc().await;
            });
            app.manage(Arc::clone(&state));

            create_workbench_window(
                handle,
                &state,
                WindowLaunchMode::Restore(initial_workspace_id),
            )?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Collate");

    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { api, .. } => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>()
                && !state.quitting.load(Ordering::SeqCst)
            {
                api.prevent_exit();
                let app_clone = app_handle.clone();
                let state_clone = Arc::clone(state.inner());
                tauri::async_runtime::spawn(async move {
                    request_app_quit(app_clone, state_clone).await;
                });
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            handle_macos_reopen(app_handle, has_visible_windows);
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_blocks_internal_core_commands() {
        assert!(allowed_methods().contains("workspace.list"));
        assert!(allowed_methods().contains("workspace.activate"));
        assert!(allowed_methods().contains("workspace.opened"));
        assert!(allowed_methods().contains("messages.cancel"));
        assert!(!allowed_methods().contains("core.hello"));
        assert!(!allowed_methods().contains("context.read"));
        assert!(!allowed_methods().contains("reviews.finish"));
        assert!(!allowed_methods().contains("commits.execute"));
    }

    #[test]
    fn every_allowed_method_is_explicitly_classified() {
        let allowed: HashSet<&str> = ALLOWED_METHODS.iter().copied().collect();
        let reads: HashSet<&str> = READ_OR_CONTROL_METHODS.iter().copied().collect();
        let writes: HashSet<&str> = WRITE_METHODS.iter().copied().collect();
        let apis: HashSet<&str> = API_TASK_METHODS.iter().copied().collect();

        assert_eq!(reads.len(), READ_OR_CONTROL_METHODS.len());
        assert_eq!(writes.len(), WRITE_METHODS.len());
        assert_eq!(apis.len(), API_TASK_METHODS.len());

        assert!(reads.is_disjoint(&writes));
        assert!(reads.is_disjoint(&apis));
        assert!(writes.is_disjoint(&apis));

        let mut union = HashSet::new();
        union.extend(&reads);
        union.extend(&writes);
        union.extend(&apis);
        assert_eq!(
            union, allowed,
            "新增 RPC 方法必须在 WRITE_METHODS / API_TASK_METHODS / READ_OR_CONTROL_METHODS 中显式归类"
        );
    }

    #[test]
    fn settings_key_whitelist_blocks_internal_git_path() {
        assert!(validate_setting_key("shell").is_ok());
        assert!(validate_setting_key("workspaceUi").is_ok());
        assert!(validate_setting_key("consistencyMode").is_ok());
        assert!(validate_setting_key("exclusions").is_ok());

        let git_path_err = validate_setting_key("gitPath").unwrap_err();
        assert_eq!(git_path_err.code, "FORBIDDEN_IPC");
        assert_eq!(
            git_path_err.i18n_key.as_deref(),
            Some("settings.forbiddenKey")
        );

        let unknown_err = validate_setting_key("arbitraryKey").unwrap_err();
        assert_eq!(unknown_err.code, "FORBIDDEN_IPC");
    }

    #[test]
    fn review_updated_event_carries_top_level_workspace_id() {
        let task = json!({
            "taskId": "11111111-1111-4111-8111-111111111111",
            "reviewId": "11111111-1111-4111-8111-111111111111",
            "workspaceId": "ws-1",
            "state": "completed",
            "reportId": "rep-1",
        });
        let ev = build_review_updated_event(task.clone());
        assert_eq!(ev["topic"], json!("review.updated"));
        assert_eq!(ev["workspaceId"], json!("ws-1"));
        assert_eq!(ev["task"], task);
    }

    #[test]
    fn navigation_guard_allows_only_local_origins() {
        assert!(is_allowed_navigation(
            &Url::parse("tauri://localhost/index.html").unwrap()
        ));
        assert!(is_allowed_navigation(
            &Url::parse("http://tauri.localhost/index.html").unwrap()
        ));
        #[cfg(debug_assertions)]
        assert!(is_allowed_navigation(
            &Url::parse("http://127.0.0.1:5173/").unwrap()
        ));
        assert!(!is_allowed_navigation(
            &Url::parse("http://127.0.0.1:9999/").unwrap()
        ));
        assert!(!is_allowed_navigation(
            &Url::parse("https://example.com").unwrap()
        ));
        assert!(!is_allowed_navigation(
            &Url::parse("file:///etc/passwd").unwrap()
        ));
    }

    #[test]
    fn shell_theme_defaults_to_light_and_preserves_saved_dark() {
        assert!(!resolve_shell_dark(None));
        assert!(!resolve_shell_dark(Some(&json!({}))));
        assert!(!resolve_shell_dark(Some(&json!({ "theme": "light" }))));
        assert!(!resolve_shell_dark(Some(&json!({ "theme": "unknown" }))));
        assert!(resolve_shell_dark(Some(&json!({ "theme": "dark" }))));

        assert_eq!(resolve_shell_accent(None), "copper");
        assert_eq!(
            resolve_shell_accent(Some(&json!({ "accent": "cyan" }))),
            "cyan"
        );
        assert_eq!(
            resolve_shell_accent(Some(&json!({ "accent": "cobalt" }))),
            "cobalt"
        );
        assert_eq!(
            resolve_shell_accent(Some(&json!({ "accent": "macaron" }))),
            "macaron"
        );
        assert_eq!(
            resolve_shell_accent(Some(&json!({ "accent": "pixel-lemon" }))),
            "pixel-lemon"
        );
        assert_eq!(
            resolve_shell_accent(Some(&json!({ "accent": "other" }))),
            "copper"
        );

        assert_eq!(
            window_background_color(false, "copper"),
            Color(255, 255, 255, 255)
        );
        assert_eq!(
            window_background_color(true, "copper"),
            Color(13, 15, 18, 255)
        );
        assert_eq!(
            window_background_color(false, "macaron"),
            Color(255, 251, 253, 255)
        );
        assert_eq!(
            window_background_color(true, "macaron"),
            Color(28, 22, 32, 255)
        );
        assert_eq!(
            window_background_color(false, "pixel-lemon"),
            Color(250, 247, 238, 255)
        );
        assert_eq!(
            window_background_color(true, "pixel-lemon"),
            Color(20, 20, 23, 255)
        );
        assert_eq!(native_window_theme(false), Theme::Light);
        assert_eq!(native_window_theme(true), Theme::Dark);
    }

    #[test]
    fn normalize_windows_shell_path_handles_verbatim_slashes_and_roots() {
        assert_eq!(
            normalize_windows_shell_path(r"D:\MySpace\ws"),
            r"D:\MySpace\ws"
        );
        assert_eq!(
            normalize_windows_shell_path(r"D:\MySpace\ws\"),
            r"D:\MySpace\ws"
        );
        assert_eq!(
            normalize_windows_shell_path(r"D:/MySpace/ws///"),
            r"D:\MySpace\ws"
        );
        assert_eq!(normalize_windows_shell_path(r"C:\"), r"C:\");
        assert_eq!(normalize_windows_shell_path(r"C:///"), r"C:\");
        assert_eq!(normalize_windows_shell_path(r"D:/"), r"D:\");
        assert_eq!(
            normalize_windows_shell_path(r"\\?\D:\MySpace\ws"),
            r"D:\MySpace\ws"
        );
        assert_eq!(normalize_windows_shell_path(r"\\?\D:\"), r"D:\");
        assert_eq!(
            normalize_windows_shell_path(r"\\?\UNC\server\share\proj\"),
            r"\\server\share\proj"
        );
        assert_eq!(
            normalize_windows_shell_path(r"\\server\share\"),
            r"\\server\share"
        );
        assert_eq!(
            normalize_windows_shell_path(r"D:\dir, with spaces & (1)\sub"),
            r"D:\dir, with spaces & (1)\sub"
        );
    }

    #[test]
    fn ensure_existing_directory_rejects_missing_and_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(ensure_existing_directory(dir.path()).is_ok());

        let missing = dir.path().join("does-not-exist");
        let missing_err = ensure_existing_directory(&missing).unwrap_err();
        assert_eq!(missing_err.code, "INTERNAL_ERROR");
        assert_eq!(
            missing_err.i18n_key.as_deref(),
            Some("workspace.openDirFailed")
        );

        let file = dir.path().join("plain.txt");
        std::fs::write(&file, "hello").expect("write file");
        let file_err = ensure_existing_directory(&file).unwrap_err();
        assert_eq!(file_err.code, "INTERNAL_ERROR");
        assert_eq!(
            file_err.i18n_key.as_deref(),
            Some("workspace.openDirFailed")
        );
    }

    #[test]
    fn format_exit_code_avoids_rust_debug_option_wrapper() {
        assert_eq!(format_exit_code(Some(1)), "exit code 1");
        assert_eq!(format_exit_code(None), "terminated by signal");
    }

    #[test]
    fn core_default_data_root_matches_tauri_app_data_dir() {
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let identifier = conf["identifier"].as_str().unwrap().to_string();
        assert_eq!(identifier, collate_core::data_dir::APP_IDENTIFIER);
        let mut ctx = tauri::test::mock_context(tauri::test::noop_assets());
        ctx.config_mut().identifier = identifier;
        let app = tauri::test::mock_builder()
            .build(ctx)
            .expect("build mock tauri app");
        let tauri_dir = app.path().app_data_dir().expect("tauri app_data_dir");
        let core_dir =
            collate_core::data_dir::resolve_default_data_root().expect("core default data root");
        assert_eq!(core_dir, tauri_dir);
    }

    #[cfg(windows)]
    #[test]
    fn shell_execute_info_matches_win32_abi_size() {
        #[cfg(target_arch = "x86")]
        assert_eq!(std::mem::size_of::<win_shell::ShellExecuteInfoW>(), 60);
        #[cfg(not(target_arch = "x86"))]
        assert_eq!(std::mem::size_of::<win_shell::ShellExecuteInfoW>(), 112);
    }
}
