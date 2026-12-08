import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mockCollate = {
  windowLabel: 'main',
  systemLocale: 'zh-CN',
  initialLocale: 'zh-CN',
  initialTheme: 'light',
  initialAccent: 'blue',
  settings: {
    set: vi.fn(),
    get: vi.fn(),
  },
  messages: {
    save: vi.fn(),
    getDraft: vi.fn(),
  },
  workspace: {
    activate: vi.fn(),
    open: vi.fn(),
    list: vi.fn(),
    forget: vi.fn(),
    opened: vi.fn(),
  },
  repository: {
    list: vi.fn(),
  },
  reviews: {
    tasks: vi.fn(),
  },
  git: {
    status: vi.fn(),
  },
  operations: {
    list: vi.fn(),
  },
};

Object.defineProperty(globalThis, 'window', {
  configurable: true,
  writable: true,
  value: { collate: mockCollate },
});

const { defaultWorkspaceUi, resolveWorkspaceUi, useApp } = await import('../src/state');

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('state.ts 并发草稿队列、切换刷盘与并发上限', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    mockCollate.settings.set.mockReset().mockResolvedValue({ ok: true, result: null });
    mockCollate.messages.save.mockReset();
    mockCollate.messages.getDraft.mockReset().mockResolvedValue({ ok: true, result: null });
    mockCollate.workspace.activate.mockReset().mockResolvedValue({
      ok: true,
      result: { workspaceId: 'ws-2', focusedExisting: false, closedCurrentWindow: false },
    });
    mockCollate.workspace.open.mockReset().mockResolvedValue({
      ok: true,
      result: { workspaceId: 'ws-2', focusedExisting: false, closedCurrentWindow: false },
    });
    mockCollate.workspace.list.mockReset().mockResolvedValue({ ok: true, result: [] });
    mockCollate.workspace.forget.mockReset().mockResolvedValue({ ok: true, result: null });
    mockCollate.workspace.opened.mockReset().mockResolvedValue({ ok: true, result: {} });
    mockCollate.repository.list.mockReset().mockResolvedValue({ ok: true, result: [] });
    mockCollate.reviews.tasks.mockReset().mockResolvedValue({ ok: true, result: [] });
    mockCollate.git.status.mockReset().mockResolvedValue({ ok: true, result: null });
    mockCollate.operations.list.mockReset().mockResolvedValue({ ok: true, result: [] });

    useApp.setState({
      activeId: 'ws-1',
      repositories: [
        {
          id: 'repo-1',
          displayName: 'r1',
          rootDisplayPath: '/r1',
          commonDirectoryIdentity: 'c1',
          objectFormat: 'sha1',
          unsupportedFeatures: [],
        },
      ],
      repoLists: {
        'ws-1': [
          {
            id: 'repo-1',
            displayName: 'r1',
            rootDisplayPath: '/r1',
            commonDirectoryIdentity: 'c1',
            objectFormat: 'sha1',
            unsupportedFeatures: [],
          },
        ],
      },
      workspaceUi: {},
      drafts: {
        'repo-1': { text: 'first', version: 0, edit: 1 },
      },
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('saveDraft 对同一仓库严格串行排队，且前一次失败不阻塞后续保存', async () => {
    const first = deferred<{ ok: false; error: { code: string; message: string } }>();
    const second = deferred<{
      ok: true;
      result: {
        id: string;
        repoId: string;
        snapshotId: string;
        ruleVersionId: string;
        text: string;
        editVersion: number;
      };
    }>();
    const third = deferred<{
      ok: true;
      result: {
        id: string;
        repoId: string;
        snapshotId: string;
        ruleVersionId: string;
        text: string;
        editVersion: number;
      };
    }>();

    const seenVersions: number[] = [];
    mockCollate.messages.save
      .mockImplementationOnce((p: { expectedEditVersion: number }) => {
        seenVersions.push(p.expectedEditVersion);
        return first.promise;
      })
      .mockImplementationOnce((p: { expectedEditVersion: number }) => {
        seenVersions.push(p.expectedEditVersion);
        return second.promise;
      })
      .mockImplementationOnce((p: { expectedEditVersion: number }) => {
        seenVersions.push(p.expectedEditVersion);
        return third.promise;
      });

    const p1 = useApp.getState().saveDraft('repo-1');
    const p2 = useApp.getState().saveDraft('repo-1');
    const p3 = useApp.getState().saveDraft('repo-1');

    // 同一时间只发出第 1 次 IPC，后两次在队列里等待。
    await Promise.resolve();
    expect(mockCollate.messages.save).toHaveBeenCalledTimes(1);

    // 第 1 次失败后，第 2 次必须继续执行（而非被前一次 rejection 直接中断）。
    first.resolve({ ok: false, error: { code: 'NETWORK_ERROR', message: 'transient' } });
    await expect(p1).rejects.toThrow('transient');

    await vi.waitFor(() => expect(mockCollate.messages.save).toHaveBeenCalledTimes(2));
    expect(seenVersions).toEqual([0, 0]);

    // 第 2 次成功把 version 推进到 1，第 3 次必须携带 version=1。
    second.resolve({
      ok: true,
      result: {
        id: 'd1',
        repoId: 'repo-1',
        snapshotId: 's1',
        ruleVersionId: 'rv1',
        text: 'first',
        editVersion: 1,
      },
    });
    await expect(p2).resolves.toMatchObject({ editVersion: 1 });

    await vi.waitFor(() => expect(mockCollate.messages.save).toHaveBeenCalledTimes(3));
    expect(seenVersions).toEqual([0, 0, 1]);

    third.resolve({
      ok: true,
      result: {
        id: 'd1',
        repoId: 'repo-1',
        snapshotId: 's1',
        ruleVersionId: 'rv1',
        text: 'first',
        editVersion: 2,
      },
    });
    await expect(p3).resolves.toMatchObject({ editVersion: 2 });
    expect(useApp.getState().drafts['repo-1'].version).toBe(2);
  });

  it('activate 切换工作空间前立即刷盘待触发的防抖草稿与 UI 修改', async () => {
    useApp.getState().edit('repo-1', 'unsaved draft before switch');
    useApp.getState().setUi({ leftWidth: 410 });
    expect(mockCollate.settings.set).not.toHaveBeenCalled();

    // 350ms 防抖到期前立即切换到 ws-2。
    await useApp.getState().activate('ws-2');

    const persistedCalls = mockCollate.settings.set.mock.calls.filter(
      (c) => (c[0] as { key: string }).key === 'workspaceUi',
    );
    expect(persistedCalls).toHaveLength(1);
    const payload = (
      persistedCalls[0][0] as {
        value: {
          workspaceId: string;
          ui?: { leftWidth?: number };
          drafts?: Record<string, { text: string }>;
        };
      }
    ).value;
    expect(payload.workspaceId).toBe('ws-1');
    expect(payload.ui?.leftWidth).toBe(410);
    expect(payload.drafts?.['repo-1']?.text).toBe('unsaved draft before switch');

    // 再推进定时器，不应重复用新 activeId 覆写。
    await vi.advanceTimersByTimeAsync(500);
    expect(
      mockCollate.settings.set.mock.calls.filter((c) => (c[0] as { key: string }).key === 'workspaceUi'),
    ).toHaveLength(1);
  });

  it('防抖自然到期落盘后，再次切换工作空间不会重复写盘', async () => {
    useApp.getState().edit('repo-1', 'persisted by debounce timer');
    await vi.advanceTimersByTimeAsync(400);

    const workspaceUiCalls = () =>
      mockCollate.settings.set.mock.calls.filter((c) => (c[0] as { key: string }).key === 'workspaceUi');
    expect(workspaceUiCalls()).toHaveLength(1);

    // 防抖定时器已自然触发并清空 persistTimer，后续切换不应再次刷盘。
    await useApp.getState().activate('ws-2');
    expect(workspaceUiCalls()).toHaveLength(1);
  });

  it('open / forgetWorkspace / syncWorkspaces 变更或清空 activeId 前都会刷盘待触发修改', async () => {
    const workspaceUiPayloads = () =>
      mockCollate.settings.set.mock.calls
        .filter((c) => (c[0] as { key: string }).key === 'workspaceUi')
        .map(
          (c) =>
            (
              c[0] as {
                value: {
                  workspaceId: string;
                  drafts?: Record<string, { text: string }>;
                };
              }
            ).value,
        );

    // 1. workspace.open 切换工作空间前刷盘旧 activeId。
    useApp.getState().edit('repo-1', 'before open');
    await useApp.getState().open();
    expect(useApp.getState().activeId).toBe('ws-2');
    expect(workspaceUiPayloads()).toHaveLength(1);
    expect(workspaceUiPayloads()[0]).toMatchObject({
      workspaceId: 'ws-1',
      drafts: { 'repo-1': { text: 'before open' } },
    });

    // 2. forgetWorkspace 无后继工作空间、清空 activeId 前刷盘。
    useApp.setState({ activeId: 'ws-1' });
    useApp.getState().edit('repo-1', 'before forget');
    await useApp.getState().forgetWorkspace('ws-1');
    expect(useApp.getState().activeId).toBe('');
    await vi.waitFor(() => expect(workspaceUiPayloads()).toHaveLength(2));
    expect(workspaceUiPayloads()[1]).toMatchObject({
      workspaceId: 'ws-1',
      drafts: { 'repo-1': { text: 'before forget' } },
    });

    // 3. syncWorkspaces 发现当前工作空间不再可见、清空 activeId 前刷盘。
    useApp.setState({ activeId: 'ws-1' });
    useApp.getState().edit('repo-1', 'before sync clear');
    await useApp.getState().syncWorkspaces();
    expect(useApp.getState().activeId).toBe('');
    await vi.waitFor(() => expect(workspaceUiPayloads()).toHaveLength(3));
    expect(workspaceUiPayloads()[2]).toMatchObject({
      workspaceId: 'ws-1',
      drafts: { 'repo-1': { text: 'before sync clear' } },
    });
  });

  it('空白窗口调用 setUi 不写入 workspaceUi 空键', () => {
    useApp.setState({ activeId: '', workspaceUi: {} });
    useApp.getState().setUi({ collapsed: true });
    expect(useApp.getState().workspaceUi).toEqual({});
  });

  it('resolveWorkspaceUi 安全读取并钳制 composerHeight 持久化高度', () => {
    expect(resolveWorkspaceUi(undefined).composerHeight).toBe(defaultWorkspaceUi.composerHeight);
    expect(resolveWorkspaceUi({ composerHeight: 184.6 }).composerHeight).toBe(185);
    expect(resolveWorkspaceUi({ composerHeight: 20 }).composerHeight).toBe(68);
    expect(resolveWorkspaceUi({ composerHeight: Number.NaN }).composerHeight).toBe(
      defaultWorkspaceUi.composerHeight,
    );
    expect(resolveWorkspaceUi({ sidebar: 'files' }).sidebar).toBe('files');
    expect(resolveWorkspaceUi({ sidebar: 'explorer' as unknown as 'commit' }).sidebar).toBe('commit');
  });

  it('refresh 在多仓库工作空间下将单仓并发数限制在 4 以内', async () => {
    const repos = Array.from({ length: 8 }, (_, i) => ({
      id: `repo-${i}`,
      displayName: `r${i}`,
      rootDisplayPath: `/r${i}`,
      commonDirectoryIdentity: `c${i}`,
      objectFormat: 'sha1',
      unsupportedFeatures: [],
    }));
    mockCollate.repository.list.mockResolvedValue({ ok: true, result: repos });

    let inFlight = 0;
    let peakInFlight = 0;
    const waiters: Array<() => void> = [];
    mockCollate.git.status.mockImplementation(({ repoId }: { repoId: string }) => {
      inFlight += 1;
      peakInFlight = Math.max(peakInFlight, inFlight);
      return new Promise((resolve) => {
        waiters.push(() => {
          inFlight -= 1;
          resolve({
            ok: true,
            result: {
              repoId,
              revision: 1,
              coreSessionId: 's1',
              branchName: 'main',
              expected: { headOid: null, indexTreeOid: null, branchRef: null, fingerprint: 'fp' },
              indexConflict: false,
              upstream: null,
              entries: [],
            },
          });
        });
      });
    });

    const refreshPromise = useApp.getState().refresh();
    await vi.waitFor(() => expect(waiters.length).toBe(4));
    expect(peakInFlight).toBe(4);

    // 释放前 4 个，后 4 个随之启动。
    while (waiters.length > 0) {
      waiters.shift()!();
      await Promise.resolve();
      await Promise.resolve();
    }
    await refreshPromise;
    expect(peakInFlight).toBeLessThanOrEqual(4);
    expect(mockCollate.git.status).toHaveBeenCalledTimes(8);
  });

  it('setSoundEnabled 持久化到 shell 设置并支持跨窗口 settings.changed 同步', async () => {
    useApp.setState({ soundEnabled: false });
    useApp.getState().setSoundEnabled(true);
    expect(useApp.getState().soundEnabled).toBe(true);
    await vi.waitFor(() =>
      expect(mockCollate.settings.set).toHaveBeenCalledWith({
        key: 'shell',
        value: { soundEnabled: true },
      }),
    );

    useApp.getState().applySettingsChanged('shell', { soundEnabled: false });
    expect(useApp.getState().soundEnabled).toBe(false);
  });
});
