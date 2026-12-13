use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const REVIEW_COMPLETE_WAV: &[u8] = include_bytes!("../assets/sounds/review-complete.wav");
const REVIEW_FAILED_WAV: &[u8] = include_bytes!("../assets/sounds/review-failed.wav");
const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(300);

/// 声音提示音类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundCue {
    Complete,
    Failed,
}

impl SoundCue {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "complete" => Some(Self::Complete),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn wav_bytes(self) -> &'static [u8] {
        match self {
            Self::Complete => REVIEW_COMPLETE_WAV,
            Self::Failed => REVIEW_FAILED_WAV,
        }
    }
}

/// 审查任务终态（仅终态会进入声音状态机）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewTerminalState {
    Completed,
    Failed,
    Cancelled,
}

impl ReviewTerminalState {
    pub fn from_state_str(state: &str) -> Option<Self> {
        match state {
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// 从持久化的 `shell` 配置解析声音通知开关（默认关闭）。
pub fn resolve_shell_sound_enabled(shell: Option<&Value>) -> bool {
    shell
        .and_then(|v| v.get("soundEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[derive(Debug, Default)]
struct BatchWave {
    pending: HashSet<String>,
    completed: usize,
    failed: usize,
    cancelled: usize,
}

/// 审查声音通知协调器（纯状态机）：
/// - 单模型审查：完成播完成音，失败播失败音，手动取消静默；
/// - 多模型批次：等当前波次所有任务全部落定后再统一判定 1 次：
///   - 最后一路因手动取消结束 → 静默；
///   - 存在任意失败（全失败或部分成功+部分失败） → 失败音；
///   - 其余且存在成功 → 完成音；
/// - 跨工作空间极短时间内连续落定做 300ms 防抖（失败音优先于完成音）。
#[derive(Debug)]
pub struct ReviewSoundCoordinator {
    batches: HashMap<String, BatchWave>,
    last_emitted: Option<(Instant, SoundCue)>,
    debounce_window: Duration,
}

impl Default for ReviewSoundCoordinator {
    fn default() -> Self {
        Self::new(DEFAULT_DEBOUNCE_WINDOW)
    }
}

impl ReviewSoundCoordinator {
    pub fn new(debounce_window: Duration) -> Self {
        Self {
            batches: HashMap::new(),
            last_emitted: None,
            debounce_window,
        }
    }

    /// 预登记多模型批次的所有任务 ID（必须在派发前调用，防止首路秒败时误判为整批结束）。
    pub fn register_batch(&mut self, batch_id: &str, task_ids: &[String]) {
        if batch_id.is_empty() || task_ids.is_empty() {
            return;
        }
        let wave = self.batches.entry(batch_id.to_string()).or_default();
        for tid in task_ids {
            if !tid.is_empty() {
                wave.pending.insert(tid.clone());
            }
        }
    }

    /// 登记单任务或已结算批次的新一轮重试/续跑任务。
    pub fn register_task(&mut self, task_id: &str, batch_id: Option<&str>) {
        if task_id.is_empty() {
            return;
        }
        if let Some(bid) = batch_id.filter(|s| !s.is_empty()) {
            self.batches
                .entry(bid.to_string())
                .or_default()
                .pending
                .insert(task_id.to_string());
        }
    }

    /// 推进任务终态并返回本波次是否结算出了候选提示音（不计入防抖，先推进状态防止批次泄漏）。
    pub fn finish_task(
        &mut self,
        task_id: &str,
        batch_id: Option<&str>,
        state: ReviewTerminalState,
    ) -> Option<SoundCue> {
        let Some(bid) = batch_id.filter(|s| !s.is_empty()) else {
            return match state {
                ReviewTerminalState::Completed => Some(SoundCue::Complete),
                ReviewTerminalState::Failed => Some(SoundCue::Failed),
                ReviewTerminalState::Cancelled => None,
            };
        };

        let settled_wave = {
            let Some(wave) = self.batches.get_mut(bid) else {
                // 兜底：若任务未预登记到批次波次中，按单任务语义处理。
                return match state {
                    ReviewTerminalState::Completed => Some(SoundCue::Complete),
                    ReviewTerminalState::Failed => Some(SoundCue::Failed),
                    ReviewTerminalState::Cancelled => None,
                };
            };
            if !wave.pending.remove(task_id) {
                return None;
            }
            match state {
                ReviewTerminalState::Completed => wave.completed += 1,
                ReviewTerminalState::Failed => wave.failed += 1,
                ReviewTerminalState::Cancelled => wave.cancelled += 1,
            }
            if !wave.pending.is_empty() {
                return None;
            }
            self.batches.remove(bid)
        };

        let wave = settled_wave?;
        // 若最后一路由用户手动取消结束，视为用户正在前台主动中止，静默不打扰。
        if state == ReviewTerminalState::Cancelled {
            return None;
        }
        if wave.failed > 0 {
            Some(SoundCue::Failed)
        } else if wave.completed > 0 {
            Some(SoundCue::Complete)
        } else {
            None
        }
    }

    /// 短时间窗口内去抖：同类提示不连响，失败音可覆盖刚响过的完成音，反之不覆盖。
    pub fn accept_for_playback(&mut self, cue: SoundCue, now: Instant) -> bool {
        if let Some((prev_at, prev_cue)) = self.last_emitted
            && now.saturating_duration_since(prev_at) < self.debounce_window
        {
            let allow_override = cue == SoundCue::Failed && prev_cue == SoundCue::Complete;
            if !allow_override {
                return false;
            }
        }
        self.last_emitted = Some((now, cue));
        true
    }
}

pub type SoundPlayFn = Arc<dyn Fn(SoundCue) + Send + Sync>;

/// 进程级声音通知服务：持有开关状态、批次协调器与平台原生播放器。
pub struct SoundService {
    enabled: AtomicBool,
    coordinator: Mutex<ReviewSoundCoordinator>,
    play_fn: SoundPlayFn,
}

impl SoundService {
    pub fn new_native(app: tauri::AppHandle, initial_enabled: bool) -> Self {
        Self::new_with_player(initial_enabled, Arc::new(move |cue| play_native(&app, cue)))
    }

    pub fn new_with_player(initial_enabled: bool, play_fn: SoundPlayFn) -> Self {
        Self {
            enabled: AtomicBool::new(initial_enabled),
            coordinator: Mutex::new(ReviewSoundCoordinator::default()),
            play_fn,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 设置页试听：不受通知开关与事件防抖约束，立即触发原生播放。
    pub fn preview(&self, cue: SoundCue) {
        (self.play_fn)(cue);
    }

    pub fn register_batch(&self, batch_id: &str, task_ids: &[String]) {
        self.coordinator
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .register_batch(batch_id, task_ids);
    }

    pub fn register_task(&self, task_id: &str, batch_id: Option<&str>) {
        self.coordinator
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .register_task(task_id, batch_id);
    }

    /// 审查任务退出时调用：始终推进批次状态防内存泄漏，仅在开启且非退出静默期时发声。
    pub fn on_task_finished(
        &self,
        task_id: &str,
        batch_id: Option<&str>,
        state_str: &str,
        suppress: bool,
    ) {
        let Some(state) = ReviewTerminalState::from_state_str(state_str) else {
            return;
        };
        let cue = {
            let mut guard = self.coordinator.lock().unwrap_or_else(|e| e.into_inner());
            let Some(candidate) = guard.finish_task(task_id, batch_id, state) else {
                return;
            };
            if suppress || !self.is_enabled() {
                return;
            }
            if !guard.accept_for_playback(candidate, Instant::now()) {
                return;
            }
            candidate
        };
        (self.play_fn)(cue);
    }
}

impl collate_engine::executor::ReviewLifecycleObserver for SoundService {
    fn register_batch(&self, batch_id: &str, task_ids: &[String]) {
        SoundService::register_batch(self, batch_id, task_ids);
    }

    fn register_task(&self, task_id: &str, batch_id: Option<&str>) {
        SoundService::register_task(self, task_id, batch_id);
    }

    fn on_task_finished(&self, task_id: &str, batch_id: Option<&str>, state: &str, suppress: bool) {
        SoundService::on_task_finished(self, task_id, batch_id, state, suppress);
    }
}

#[cfg(target_os = "macos")]
fn play_native(app: &tauri::AppHandle, cue: SoundCue) {
    use objc2::{AnyThread, rc::Retained};
    use objc2_app_kit::NSSound;
    use objc2_foundation::NSData;
    use std::cell::RefCell;

    thread_local! {
        // 在主线程保活当前正在播放的 NSSound 实例，避免提前 drop 导致音频截断。
        static ACTIVE_SOUND: RefCell<Option<Retained<NSSound>>> = const { RefCell::new(None) };
    }

    let _ = app.run_on_main_thread(move || {
        let data = NSData::with_bytes(cue.wav_bytes());
        let Some(sound) = NSSound::initWithData(NSSound::alloc(), &data) else {
            return;
        };
        ACTIVE_SOUND.with(|slot| {
            let mut guard = slot.borrow_mut();
            if let Some(prev) = guard.take() {
                let _ = prev.stop();
            }
            let _ = sound.play();
            *guard = Some(sound);
        });
    });
}

#[cfg(windows)]
mod win_audio {
    use super::SoundCue;
    use std::{
        ffi::c_void,
        ptr,
        sync::{Arc, Condvar, Mutex, OnceLock},
    };

    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(psz_sound: *const c_void, hmod: *mut c_void, fdw_sound: u32) -> i32;
    }

    struct Queue {
        slot: Mutex<Option<SoundCue>>,
        ready: Condvar,
    }

    fn worker_queue() -> &'static Arc<Queue> {
        static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();
        QUEUE.get_or_init(|| {
            let queue = Arc::new(Queue {
                slot: Mutex::new(None),
                ready: Condvar::new(),
            });
            let worker_q = Arc::clone(&queue);
            let _ = std::thread::Builder::new()
                .name("collate-sound".to_string())
                .spawn(move || {
                    loop {
                        let cue = {
                            let mut guard = worker_q.slot.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.is_none() {
                                guard = worker_q
                                    .ready
                                    .wait(guard)
                                    .unwrap_or_else(|e| e.into_inner());
                            }
                            guard.take()
                        };
                        if let Some(cue) = cue {
                            let bytes: &'static [u8] = cue.wav_bytes();
                            // `bytes` 位于静态只读段（'static），异步播放期间地址恒定有效。
                            unsafe {
                                PlaySoundW(
                                    bytes.as_ptr().cast(),
                                    ptr::null_mut(),
                                    SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                                );
                            }
                        }
                    }
                });
            queue
        })
    }

    pub fn play(cue: SoundCue) {
        let queue = worker_queue();
        let mut guard = queue.slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(cue);
        queue.ready.notify_one();
    }
}

#[cfg(windows)]
fn play_native(_app: &tauri::AppHandle, cue: SoundCue) {
    win_audio::play(cue);
}

#[cfg(not(any(target_os = "macos", windows)))]
fn play_native(_app: &tauri::AppHandle, _cue: SoundCue) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn embedded_wav_assets_have_valid_riff_headers() {
        for cue in [SoundCue::Complete, SoundCue::Failed] {
            let bytes = cue.wav_bytes();
            assert!(bytes.len() > 44, "WAV asset too small");
            assert_eq!(&bytes[0..4], b"RIFF");
            assert_eq!(&bytes[8..12], b"WAVE");
            assert_eq!(&bytes[12..16], b"fmt ");
            // PCM format = 1, mono = 1, 16-bit
            assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 1);
            assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1);
            assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 16);
        }
    }

    #[test]
    fn shell_sound_enabled_defaults_to_false() {
        assert!(!resolve_shell_sound_enabled(None));
        assert!(!resolve_shell_sound_enabled(Some(&json!({}))));
        assert!(!resolve_shell_sound_enabled(Some(
            &json!({ "soundEnabled": false })
        )));
        assert!(!resolve_shell_sound_enabled(Some(
            &json!({ "soundEnabled": "true" })
        )));
        assert!(resolve_shell_sound_enabled(Some(
            &json!({ "soundEnabled": true })
        )));
    }

    #[test]
    fn single_model_review_plays_on_complete_and_fail_but_not_cancel() {
        let mut coord = ReviewSoundCoordinator::default();
        assert_eq!(
            coord.finish_task("t1", None, ReviewTerminalState::Completed),
            Some(SoundCue::Complete)
        );
        assert_eq!(
            coord.finish_task("t2", None, ReviewTerminalState::Failed),
            Some(SoundCue::Failed)
        );
        assert_eq!(
            coord.finish_task("t3", None, ReviewTerminalState::Cancelled),
            None
        );
    }

    #[test]
    fn multi_model_batch_waits_for_all_models_before_playing_complete() {
        let mut coord = ReviewSoundCoordinator::default();
        coord.register_batch("b1", &["t1".into(), "t2".into(), "t3".into()]);

        assert_eq!(
            coord.finish_task("t1", Some("b1"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("t2", Some("b1"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("t3", Some("b1"), ReviewTerminalState::Completed),
            Some(SoundCue::Complete)
        );
        assert!(!coord.batches.contains_key("b1"));
    }

    #[test]
    fn multi_model_batch_plays_failed_once_when_all_fail_or_partially_fail() {
        // 全失败：只在全部落定后播 1 次失败音。
        let mut coord = ReviewSoundCoordinator::default();
        coord.register_batch("b-all-fail", &["t1".into(), "t2".into()]);
        assert_eq!(
            coord.finish_task("t1", Some("b-all-fail"), ReviewTerminalState::Failed),
            None
        );
        assert_eq!(
            coord.finish_task("t2", Some("b-all-fail"), ReviewTerminalState::Failed),
            Some(SoundCue::Failed)
        );

        // 部分成功 + 部分失败（先失败后成功）：等全部落定后播失败音（策略 1.a）。
        coord.register_batch("b-partial-1", &["a".into(), "b".into(), "c".into()]);
        assert_eq!(
            coord.finish_task("a", Some("b-partial-1"), ReviewTerminalState::Failed),
            None
        );
        assert_eq!(
            coord.finish_task("b", Some("b-partial-1"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("c", Some("b-partial-1"), ReviewTerminalState::Completed),
            Some(SoundCue::Failed)
        );

        // 部分成功 + 部分失败（先成功后失败）：同样在全部落定后播失败音。
        coord.register_batch("b-partial-2", &["x".into(), "y".into()]);
        assert_eq!(
            coord.finish_task("x", Some("b-partial-2"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("y", Some("b-partial-2"), ReviewTerminalState::Failed),
            Some(SoundCue::Failed)
        );
    }

    #[test]
    fn multi_model_batch_cancellation_rules_stay_quiet_when_user_stops_last_task() {
        let mut coord = ReviewSoundCoordinator::default();
        // 全部取消：静默。
        coord.register_batch("b-cancel-all", &["t1".into(), "t2".into()]);
        assert_eq!(
            coord.finish_task("t1", Some("b-cancel-all"), ReviewTerminalState::Cancelled),
            None
        );
        assert_eq!(
            coord.finish_task("t2", Some("b-cancel-all"), ReviewTerminalState::Cancelled),
            None
        );

        // 一路成功，剩余被用户取消：最后落定为手动取消，静默。
        coord.register_batch("b-cancel-tail", &["t1".into(), "t2".into()]);
        assert_eq!(
            coord.finish_task("t1", Some("b-cancel-tail"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("t2", Some("b-cancel-tail"), ReviewTerminalState::Cancelled),
            None
        );

        // 先手动取消一路慢模型，剩余模型后续自然完成：播放完成音。
        coord.register_batch("b-cancel-early", &["slow".into(), "fast".into()]);
        assert_eq!(
            coord.finish_task(
                "slow",
                Some("b-cancel-early"),
                ReviewTerminalState::Cancelled
            ),
            None
        );
        assert_eq!(
            coord.finish_task(
                "fast",
                Some("b-cancel-early"),
                ReviewTerminalState::Completed
            ),
            Some(SoundCue::Complete)
        );
    }

    #[test]
    fn settled_batch_retry_wave_tracks_single_and_multi_retries_cleanly() {
        let mut coord = ReviewSoundCoordinator::default();
        coord.register_batch("b1", &["t1".into(), "t2".into(), "t3".into()]);
        assert_eq!(
            coord.finish_task("t1", Some("b1"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("t2", Some("b1"), ReviewTerminalState::Failed),
            None
        );
        assert_eq!(
            coord.finish_task("t3", Some("b1"), ReviewTerminalState::Failed),
            Some(SoundCue::Failed)
        );

        // 用户在已结算批次上同时重试两路失败模型，合并为同一新波次。
        coord.register_task("t2-retry", Some("b1"));
        coord.register_task("t3-retry", Some("b1"));
        assert_eq!(
            coord.finish_task("t2-retry", Some("b1"), ReviewTerminalState::Completed),
            None
        );
        assert_eq!(
            coord.finish_task("t3-retry", Some("b1"), ReviewTerminalState::Completed),
            Some(SoundCue::Complete)
        );
    }

    #[test]
    fn debounce_deduplicates_same_cue_and_prioritizes_failure_over_complete() {
        let mut coord = ReviewSoundCoordinator::new(Duration::from_millis(300));
        let t0 = Instant::now();
        assert!(coord.accept_for_playback(SoundCue::Complete, t0));
        // 同窗口重复完成音被抑制。
        assert!(!coord.accept_for_playback(SoundCue::Complete, t0 + Duration::from_millis(100)));
        // 同窗口失败音允许覆盖完成音。
        assert!(coord.accept_for_playback(SoundCue::Failed, t0 + Duration::from_millis(120)));
        // 紧随失败音之后的完成音被抑制。
        assert!(!coord.accept_for_playback(SoundCue::Complete, t0 + Duration::from_millis(200)));
        // 超过防抖窗口后恢复正常。
        assert!(coord.accept_for_playback(SoundCue::Complete, t0 + Duration::from_millis(500)));
    }

    #[test]
    fn sound_service_respects_enabled_flag_suppress_and_preview() {
        let played = Arc::new(Mutex::new(Vec::<SoundCue>::new()));
        let rec = Arc::clone(&played);
        let svc = SoundService::new_with_player(
            false,
            Arc::new(move |cue| rec.lock().unwrap().push(cue)),
        );

        // 关闭状态下审查完成不发声，但预览试听始终发声。
        svc.on_task_finished("t1", None, "completed", false);
        assert!(played.lock().unwrap().is_empty());

        svc.preview(SoundCue::Complete);
        svc.preview(SoundCue::Failed);
        assert_eq!(
            *played.lock().unwrap(),
            vec![SoundCue::Complete, SoundCue::Failed]
        );
        played.lock().unwrap().clear();

        // 开启后正常发声，退出静默期（suppress=true）不发声。
        svc.set_enabled(true);
        svc.on_task_finished("t2", None, "completed", true);
        assert!(played.lock().unwrap().is_empty());

        svc.on_task_finished("t3", None, "completed", false);
        assert_eq!(*played.lock().unwrap(), vec![SoundCue::Complete]);
    }
}
