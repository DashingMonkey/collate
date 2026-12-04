import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { IPC_METHODS } from '../shared/methods';
import type { AccentTheme, AppEvent, ColorTheme, ResolvedLocale, WindowBootMode } from '../shared/types';
import { resolveAccent, resolveTheme, syncDocumentAppearance } from './workbench';

interface CollateBootPayload {
  platform?: string;
  systemLocale?: ResolvedLocale;
  initialLocale?: ResolvedLocale;
  initialTheme?: ColorTheme;
  initialAccent?: AccentTheme;
  windowLabel?: string;
  initialMode?: WindowBootMode;
  initialWorkspaceId?: string | null;
}

declare global {
  interface Window {
    __COLLATE_BOOT__?: CollateBootPayload;
  }
}

function detectPlatformFallback(): string {
  if (typeof navigator === 'undefined') return 'linux';
  const ua = navigator.userAgent;
  if (ua.includes('Macintosh')) return 'darwin';
  if (ua.includes('Windows')) return 'win32';
  return 'linux';
}

function normalizeLocale(raw: unknown, fallback: ResolvedLocale): ResolvedLocale {
  return raw === 'en' || raw === 'zh-CN' ? raw : fallback;
}

function normalizeBootMode(raw: unknown): WindowBootMode {
  return raw === 'empty' ? 'empty' : 'restore';
}

/**
 * 在 Tauri v2 环境下自动挂载与原 preload 同构的 `window.collate` 桥接对象，
 * 使上层渲染代码（100+ 处调用点）完全零侵入。
 */
export function ensureCollateBridge(): void {
  if (typeof window === 'undefined' || window.collate) return;
  if (!isTauri()) return;

  const boot = window.__COLLATE_BOOT__ ?? {};
  const systemLocale = normalizeLocale(boot.systemLocale, 'zh-CN');
  const initialLocale = normalizeLocale(boot.initialLocale, systemLocale);
  const initialTheme = resolveTheme(boot.initialTheme);
  const initialAccent = resolveAccent(boot.initialAccent);
  const platform =
    typeof boot.platform === 'string' && boot.platform ? boot.platform : detectPlatformFallback();
  const windowLabel =
    typeof boot.windowLabel === 'string' && boot.windowLabel
      ? boot.windowLabel
      : getCurrentWindow().label || 'main';
  const initialMode = normalizeBootMode(boot.initialMode);
  const initialWorkspaceId =
    typeof boot.initialWorkspaceId === 'string' && boot.initialWorkspaceId ? boot.initialWorkspaceId : null;

  syncDocumentAppearance(initialTheme, initialAccent);

  const bridge: Record<string, unknown> = {};
  for (const method of IPC_METHODS) {
    const [namespace, action] = method.split('.');
    const group = (bridge[namespace] ??= {}) as Record<string, unknown>;
    group[action] = (params: unknown) => invoke('collate_rpc', { method, params: params ?? {} });
  }
  bridge.platform = platform;
  bridge.systemLocale = systemLocale;
  bridge.initialLocale = initialLocale;
  bridge.initialTheme = initialTheme;
  bridge.initialAccent = initialAccent;
  bridge.windowLabel = windowLabel;
  bridge.initialMode = initialMode;
  bridge.initialWorkspaceId = initialWorkspaceId;
  bridge.onEvent = (listener: (event: AppEvent) => void) => {
    let active = true;
    let unlisten: (() => void) | undefined;
    // 显式按当前窗口 label 订阅：Tauri v2 默认 `EventTarget::Any` 会收到发往其他窗口的 `emit_to` 事件。
    void listen<AppEvent>(
      'collate:event',
      (event) => {
        if (active) listener(event.payload);
      },
      { target: windowLabel },
    ).then((fn) => {
      if (!active) fn();
      else unlisten = fn;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  };

  window.collate = bridge as unknown as Window['collate'];
}

let tauriWindowRevealed = false;

/**
 * 唤出初始隐藏的 Tauri 窗口并聚焦。
 *
 * 不能把 `.show()` 放进 `requestAnimationFrame`：macOS `WKWebView` 在 `visible: false`
 * 状态下会挂起帧调度，导致回调永不触发、窗口长期不可见。参考 Yaak 等主流 Tauri v2
 * 应用，在首帧 DOM 提交后直接调用 `show()` 与 `setFocus()`，并由 Rust 侧 `on_page_load`
 * 兜底。
 */
export function revealTauriWindow(): Promise<void> {
  if (tauriWindowRevealed || typeof window === 'undefined' || !isTauri()) {
    return Promise.resolve();
  }
  tauriWindowRevealed = true;
  const win = getCurrentWindow();
  return win
    .show()
    .then(() => win.setFocus().catch(() => {}))
    .catch((err) => {
      tauriWindowRevealed = false;
      console.error('[collate] failed to reveal main window:', err);
    });
}

/** 仅供单元测试重置单次唤出保护状态。 */
export function resetTauriWindowRevealForTest(): void {
  tauriWindowRevealed = false;
}

ensureCollateBridge();
