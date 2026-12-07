import { describe, expect, it, vi } from 'vitest';
import {
  syncToastPortal,
  type ToastPopoverElement,
  type ToastPortalContainer,
  type ToastPortalDialog,
  type ToastPortalHost,
} from '../src/components/Toast';
import {
  getTopModalDialog,
  registerModalDialog,
  subscribeTopModalDialog,
  unregisterModalDialog,
} from '../src/dialog';
import { createToast, defaultTtl, dropToast, pushToast, TOAST_LIMIT } from '../src/toast';

describe('右下角通知栈', () => {
  it('按类型给出默认停留时间，错误比成功提示留得久', () => {
    expect(defaultTtl('error')).toBeGreaterThan(defaultTtl('warning'));
    expect(defaultTtl('warning')).toBeGreaterThan(defaultTtl('success'));
    expect(createToast('success', '已提交').ttl).toBe(defaultTtl('success'));
  });

  it('ttl 传 0 表示常驻，负数也按常驻处理', () => {
    expect(createToast('error', '仓库不可用', { ttl: 0 }).ttl).toBe(0);
    expect(createToast('error', '仓库不可用', { ttl: -5 }).ttl).toBe(0);
  });

  it('同 id 的提示在原位合并计数并刷新时间，不新增一条', () => {
    const first = createToast('error', '无法读取仓库', { id: 'repo' }, 1000);
    const list = pushToast([], first);
    const again = createToast('error', '无法读取仓库', { id: 'repo' }, 5000);
    const merged = pushToast(list, again);
    expect(merged).toHaveLength(1);
    expect(merged[0].count).toBe(2);
    expect(merged[0].createdAt).toBe(5000);
  });

  it('合并后保持原位置，新提示仍从底部进入', () => {
    const list = pushToast(
      pushToast([], createToast('info', '第一条', {}, 1)),
      createToast('info', '第二条', {}, 2),
    );
    const merged = pushToast(list, createToast('info', '第一条', {}, 3));
    expect(merged.map((toast) => toast.message)).toEqual(['第一条', '第二条']);
    expect(merged[0].count).toBe(2);
  });

  it('超过上限时优先丢弃最旧的临时提示，常驻提示保留', () => {
    const sticky = createToast('error', '仓库不可用', { ttl: 0 }, 0);
    let list = pushToast([], sticky);
    for (let index = 0; index < TOAST_LIMIT; index++)
      list = pushToast(list, createToast('success', `第 ${index} 条`, {}, index + 1));
    expect(list).toHaveLength(TOAST_LIMIT);
    expect(list.some((toast) => toast.message === '仓库不可用')).toBe(true);
    expect(list.some((toast) => toast.message === '第 0 条')).toBe(false);
  });

  it('全部为常驻时仍受上限约束', () => {
    let list = pushToast([], createToast('error', '一', { ttl: 0 }, 1));
    for (const [index, message] of ['二', '三', '四', '五'].entries())
      list = pushToast(list, createToast('error', message, { ttl: 0 }, index + 2));
    expect(list).toHaveLength(TOAST_LIMIT);
    expect(list.map((toast) => toast.message)).toEqual(['二', '三', '四', '五']);
  });

  it('关闭不存在的提示不改变原数组', () => {
    const list = [createToast('info', '提示', {}, 1)];
    expect(dropToast(list, 'missing')).toBe(list);
    expect(dropToast(list, list[0].id)).toEqual([]);
  });
});

function createFakeDialog(open = true, isConnected = true): ToastPortalDialog & { children: unknown[] } {
  const dialog: ToastPortalDialog & { children: unknown[] } = {
    open,
    isConnected,
    children: [],
    appendChild(node: Node) {
      const host = node as unknown as ToastPortalHost;
      host.parentNode = dialog;
      dialog.children.push(node);
      return node;
    },
  };
  return dialog;
}

function createFakeContainer(): ToastPortalContainer & { children: unknown[] } {
  const container: ToastPortalContainer & { children: unknown[] } = {
    children: [],
    appendChild(node: Node) {
      const host = node as unknown as ToastPortalHost;
      host.parentNode = container;
      container.children.push(node);
      return node;
    },
  };
  return container;
}

function createFakePopover(initialOpen = false): ToastPopoverElement & {
  isOpen: boolean;
  calls: string[];
} {
  const pop = {
    isOpen: initialOpen,
    calls: [] as string[],
    matches(selector: string) {
      return selector === ':popover-open' && pop.isOpen;
    },
    showPopover() {
      pop.calls.push('show');
      pop.isOpen = true;
    },
    hidePopover() {
      pop.calls.push('hide');
      pop.isOpen = false;
    },
  };
  return pop;
}

describe('模态 dialog 栈追踪', () => {
  it('按 LIFO 顺序维护栈顶模态框，并在嵌套弹窗开关时通知订阅者', () => {
    const settings = createFakeDialog() as unknown as HTMLDialogElement;
    const confirm = createFakeDialog() as unknown as HTMLDialogElement;
    const seen: Array<HTMLDialogElement | null> = [];
    const unsubscribe = subscribeTopModalDialog((top) => seen.push(top));

    try {
      expect(getTopModalDialog()).toBeNull();

      registerModalDialog(settings);
      expect(getTopModalDialog()).toBe(settings);

      registerModalDialog(confirm);
      expect(getTopModalDialog()).toBe(confirm);

      // 重复注册已有 dialog 会提升到栈顶
      registerModalDialog(settings);
      expect(getTopModalDialog()).toBe(settings);

      unregisterModalDialog(settings);
      expect(getTopModalDialog()).toBe(confirm);

      unregisterModalDialog(confirm);
      expect(getTopModalDialog()).toBeNull();

      // 重复注销幂等，不触发多余通知
      unregisterModalDialog(confirm);
      expect(seen).toEqual([settings, confirm, settings, confirm, null]);
    } finally {
      unsubscribe();
      unregisterModalDialog(settings);
      unregisterModalDialog(confirm);
    }
  });

  it('自动过滤已关闭或已脱离文档的过期 dialog 引用', () => {
    const stale = createFakeDialog(true, true);
    const underlying = createFakeDialog(true, true);
    const staleEl = stale as unknown as HTMLDialogElement;
    const underlyingEl = underlying as unknown as HTMLDialogElement;

    try {
      registerModalDialog(underlyingEl);
      registerModalDialog(staleEl);
      expect(getTopModalDialog()).toBe(staleEl);

      stale.open = false;
      expect(getTopModalDialog()).toBe(underlyingEl);

      underlying.isConnected = false;
      expect(getTopModalDialog()).toBeNull();
    } finally {
      unregisterModalDialog(staleEl);
      unregisterModalDialog(underlyingEl);
    }
  });
});

describe('syncToastPortal 跨模态框挂载与 Top Layer 同步', () => {
  it('无模态框时挂入 body，设置弹窗打开后迁入 dialog 子树并重新置顶 popover', () => {
    const body = createFakeContainer();
    const settings = createFakeDialog();
    const host: ToastPortalHost = { parentNode: null };
    const popover = createFakePopover(false);

    // 1. 主界面先弹出一条 toast
    syncToastPortal({ host, popover, topDialog: null, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(body);
    expect(popover.isOpen).toBe(true);
    expect(popover.calls).toEqual(['show']);

    // 2. 随后打开设置弹窗：宿主迁入 settings，并先 hide 再 show 确保排在新 dialog 上方
    syncToastPortal({ host, popover, topDialog: settings, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(settings);
    expect(popover.isOpen).toBe(true);
    expect(popover.calls).toEqual(['show', 'hide', 'show']);

    // 3. 在设置弹窗内点击「检查更新」触发新 toast：宿主已在 settings 中，不重复迁移
    popover.calls.length = 0;
    const appendSpy = vi.spyOn(settings, 'appendChild');
    syncToastPortal({ host, popover, topDialog: settings, fallbackParent: body, hasToasts: true });
    expect(appendSpy).not.toHaveBeenCalled();
    expect(popover.calls).toEqual([]);
  });

  it('嵌套模态框打开与关闭时沿栈迁移，并在弹窗全关后保留常驻 toast 到 body', () => {
    const body = createFakeContainer();
    const settings = createFakeDialog();
    const confirm = createFakeDialog();
    const host: ToastPortalHost = { parentNode: null };
    const popover = createFakePopover(false);

    // 设置弹窗已打开且暂无 toast
    syncToastPortal({ host, popover, topDialog: settings, fallbackParent: body, hasToasts: false });
    expect(host.parentNode).toBe(settings);
    expect(popover.isOpen).toBe(false);

    // 发现新版本常驻 toast 出现
    syncToastPortal({ host, popover, topDialog: settings, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(settings);
    expect(popover.isOpen).toBe(true);

    // 打开嵌套确认框：宿主迁入 confirm，避免被 confirm 的 showModal() 标为 inert
    syncToastPortal({ host, popover, topDialog: confirm, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(confirm);
    expect(popover.isOpen).toBe(true);

    // 关闭确认框：宿主回到 settings
    syncToastPortal({ host, popover, topDialog: settings, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(settings);
    expect(popover.isOpen).toBe(true);

    // 关闭设置弹窗：宿主回到 body，常驻 toast 继续保持打开
    syncToastPortal({ host, popover, topDialog: null, fallbackParent: body, hasToasts: true });
    expect(host.parentNode).toBe(body);
    expect(popover.isOpen).toBe(true);

    // toast 全部清空后收起 popover
    syncToastPortal({ host, popover, topDialog: null, fallbackParent: body, hasToasts: false });
    expect(popover.isOpen).toBe(false);
  });

  it('忽略已关闭或未挂载的 dialog，并在不支持 Popover API 时安全降级', () => {
    const body = createFakeContainer();
    const closedDialog = createFakeDialog(false, true);
    const host: ToastPortalHost = { parentNode: null };
    const unsupportedPopover: ToastPopoverElement = {
      matches: () => false,
    };

    expect(() =>
      syncToastPortal({
        host,
        popover: unsupportedPopover,
        topDialog: closedDialog,
        fallbackParent: body,
        hasToasts: true,
      }),
    ).not.toThrow();
    expect(host.parentNode).toBe(body);
  });
});
