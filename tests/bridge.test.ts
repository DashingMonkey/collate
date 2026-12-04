import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn(() => true),
  listen: vi.fn(() => Promise.resolve(() => {})),
  show: vi.fn<() => Promise<void>>(() => Promise.resolve()),
  setFocus: vi.fn<() => Promise<void>>(() => Promise.resolve()),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  isTauri: tauriMocks.isTauri,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: tauriMocks.listen,
}));

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    label: 'win-2',
    show: tauriMocks.show,
    setFocus: tauriMocks.setFocus,
  }),
}));

import { ensureCollateBridge, resetTauriWindowRevealForTest, revealTauriWindow } from '../src/bridge';

describe('Tauri 主窗口唤出', () => {
  const originalWindow = globalThis.window;

  beforeEach(() => {
    resetTauriWindowRevealForTest();
    tauriMocks.isTauri.mockReset().mockReturnValue(true);
    tauriMocks.show.mockReset().mockResolvedValue(undefined);
    tauriMocks.setFocus.mockReset().mockResolvedValue(undefined);
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      writable: true,
      value: {
        requestAnimationFrame: vi.fn(() => {
          throw new Error('revealTauriWindow 不应依赖在隐藏 WKWebView 中会挂起的 requestAnimationFrame');
        }),
      },
    });
  });

  afterEach(() => {
    if (originalWindow === undefined) {
      Reflect.deleteProperty(globalThis, 'window');
    } else {
      Object.defineProperty(globalThis, 'window', {
        configurable: true,
        writable: true,
        value: originalWindow,
      });
    }
    vi.restoreAllMocks();
  });

  it('直接调用 show 与 setFocus，不依赖 requestAnimationFrame 且重复调用仅执行一次', async () => {
    await revealTauriWindow();
    await revealTauriWindow();

    expect(tauriMocks.show).toHaveBeenCalledTimes(1);
    expect(tauriMocks.setFocus).toHaveBeenCalledTimes(1);
    expect(globalThis.window.requestAnimationFrame).not.toHaveBeenCalled();
  });

  it('show 失败时重置单次锁允许重试；setFocus 失败不影响已成功显示的窗口', async () => {
    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    tauriMocks.show.mockRejectedValueOnce(new Error('transient'));

    await revealTauriWindow();
    expect(tauriMocks.show).toHaveBeenCalledTimes(1);
    expect(errSpy).toHaveBeenCalledTimes(1);

    tauriMocks.setFocus.mockRejectedValueOnce(new Error('focus denied'));
    await revealTauriWindow();
    await revealTauriWindow();

    expect(tauriMocks.show).toHaveBeenCalledTimes(2);
    expect(tauriMocks.setFocus).toHaveBeenCalledTimes(1);
  });

  it('非 Tauri 环境下静默跳过', async () => {
    tauriMocks.isTauri.mockReturnValue(false);

    await revealTauriWindow();

    expect(tauriMocks.show).not.toHaveBeenCalled();
    expect(tauriMocks.setFocus).not.toHaveBeenCalled();
  });

  it('挂载多窗口桥接时透传启动模式，并按当前窗口 label 隔离订阅事件', () => {
    tauriMocks.listen.mockReset().mockResolvedValue(() => {});
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      writable: true,
      value: {
        __COLLATE_BOOT__: {
          platform: 'darwin',
          windowLabel: 'win-2',
          initialMode: 'empty',
          initialWorkspaceId: null,
        },
      },
    });

    ensureCollateBridge();

    expect(globalThis.window.collate.windowLabel).toBe('win-2');
    expect(globalThis.window.collate.initialMode).toBe('empty');
    expect(globalThis.window.collate.initialWorkspaceId).toBeNull();

    const off = globalThis.window.collate.onEvent(() => {});
    expect(tauriMocks.listen).toHaveBeenCalledWith('collate:event', expect.any(Function), {
      target: 'win-2',
    });
    off();
  });
});
