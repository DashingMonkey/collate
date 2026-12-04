import { describe, expect, it } from 'vitest';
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
