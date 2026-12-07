import { describe, expect, it, vi } from 'vitest';
import {
  applyFloatingIndicator,
  applyStretchClip,
  beginResizeDrag,
  computeFlipOriginDelta,
  computeFloatingMenuLayout,
  computeInsetClip,
  computeStretchClip,
  easeStandard,
  motionDuration,
  normalizeInsetClip,
  parseClipBottomPx,
  parseTranslateXY,
  scrollChildIntoViewX,
} from '../src/motion';

describe('motion helpers', () => {
  it('easeStandard 在端点与中段保持单调平滑', () => {
    expect(easeStandard(0)).toBeCloseTo(0, 5);
    expect(easeStandard(1)).toBeCloseTo(1, 5);
    expect(easeStandard(-0.5)).toBeCloseTo(0, 5);
    expect(easeStandard(1.5)).toBeCloseTo(1, 5);
    let prev = 0;
    for (let i = 1; i <= 10; i++) {
      const cur = easeStandard(i / 10);
      expect(cur).toBeGreaterThanOrEqual(prev);
      prev = cur;
    }
    // 减速特性：前 30% 时间应走完超过一半行程
    expect(easeStandard(0.3)).toBeGreaterThan(0.65);
  });

  it('motionDuration 键盘触发时缩短约 25%', () => {
    expect(motionDuration(240, false)).toBe(240);
    expect(motionDuration(240, true)).toBe(180);
    expect(motionDuration(100, true)).toBe(80);
  });

  it('normalizeInsetClip 将 1/2/3/4 值简写规范化为四值 + round', () => {
    expect(normalizeInsetClip('inset(0px round 9px)')).toBe('inset(0px 0px 0px 0px round 9px)');
    expect(normalizeInsetClip('inset(10px 4px round 8px)')).toBe('inset(10px 4px 10px 4px round 8px)');
    expect(normalizeInsetClip('inset(10px 2px 150px round 9px)')).toBe('inset(10px 2px 150px 2px round 9px)');
    expect(normalizeInsetClip('inset(12px 0px 80px 0px)')).toBe('inset(12px 0px 80px 0px round 9px)');
    expect(normalizeInsetClip('none')).toBeNull();
    expect(normalizeInsetClip(null)).toBeNull();
  });

  it('parseClipBottomPx 准确解析 px/百分比与各种 inset 简写并钳制在容器高度内', () => {
    expect(parseClipBottomPx('inset(0px 0px 108.5px 0px)', 180)).toBeCloseTo(108.5, 4);
    expect(parseClipBottomPx('inset(0px 0px 96px)', 180)).toBe(96);
    expect(parseClipBottomPx('inset(20px 0px)', 180)).toBe(20);
    expect(parseClipBottomPx('inset(0px)', 180)).toBe(0);
    expect(parseClipBottomPx('inset(0px 0px 50% 0px)', 180)).toBe(90);
    expect(parseClipBottomPx('inset(0px 0px 42px 0px round 6px)', 180)).toBe(42);
    expect(parseClipBottomPx('inset(0px 0px 300px 0px)', 180)).toBe(180);
    expect(parseClipBottomPx('none', 180)).toBe(0);
    expect(parseClipBottomPx(undefined, 180)).toBe(0);
  });

  it('computeFlipOriginDelta 计算中心偏移与最小缩放兜底', () => {
    const delta = computeFlipOriginDelta(
      { left: 900, top: 10, width: 28, height: 28 },
      { left: 200, top: 100, width: 880, height: 640 },
      0.16,
    );
    expect(delta.dx).toBeCloseTo(914 - 640, 2);
    expect(delta.dy).toBeCloseTo(24 - 420, 2);
    expect(delta.sx).toBe(0.16);
    expect(delta.sy).toBe(0.16);
  });

  it('computeInsetClip 精确计算内部卡片相对外部容器的四边裁剪', () => {
    const res = computeInsetClip(
      { top: 112, right: 612, bottom: 192, left: 112 },
      { top: 100, right: 620, bottom: 500, left: 100 },
      '8px',
    );
    expect(res.top).toBe(12);
    expect(res.right).toBe(8);
    expect(res.bottom).toBe(308);
    expect(res.left).toBe(12);
    expect(res.clip).toBe('inset(12.0px 8.0px 308.0px 12.0px round 8px)');
  });

  it('computeStretchClip 右移时右侧前缘先行、中段纵向轻微压缩', () => {
    const frames = computeStretchClip(
      300,
      34,
      { left: 4, width: 90, top: 3, height: 28 },
      { left: 196, width: 100, top: 3, height: 28 },
      { squash: 0.08, radius: 5 },
    );
    expect(frames.startClip).toBe('inset(3.0px 206.0px 3.0px 4.0px round 5px)');
    expect(frames.endClip).toBe('inset(3.0px 4.0px 3.0px 196.0px round 5px)');
    // 中段高度被上下各压约 2.2px（3 + 2.24 = 5.2px），右边先伸到接近 4px、左边滞后
    expect(frames.midClip).toContain('inset(5.2px ');
    expect(frames.midClip).toContain(' 5.2px ');
  });

  it('computeFloatingMenuLayout 限制宽度并在贴近右/下边缘时自动收敛与上翻', () => {
    // 贴近窗口右缘：matchTriggerWidth 时严格对齐触发器宽度且不越过视口右边
    const blockLayout = computeFloatingMenuLayout(
      { left: 930, right: 1250, top: 120, bottom: 150, width: 320 },
      { width: 1280, height: 800 },
      { width: 420, height: 180 },
      { matchTriggerWidth: true },
    );
    expect(blockLayout.width).toBe(320);
    expect(blockLayout.left).toBe(930);
    expect(blockLayout.left + blockLayout.width!).toBeLessThanOrEqual(1272);
    expect(blockLayout.placement).toBe('bottom');
    expect(blockLayout.top).toBe(154);

    // 贴近窗口底缘且上方空间更足：自动向上翻转并贴合底角展开原点
    const flipped = computeFloatingMenuLayout(
      { left: 1080, right: 1260, top: 720, bottom: 750, width: 180 },
      { width: 1280, height: 800 },
      { width: 260, height: 220 },
      { align: 'right', minWidth: 180, maxWidth: 340 },
    );
    expect(flipped.placement).toBe('top');
    expect(flipped.bottom).toBe(84);
    expect(flipped.left + 260).toBeLessThanOrEqual(1272);
    expect(flipped.transformOrigin).toBe('bottom right');
  });

  it('parseTranslateXY 正确解析 2D/3D 矩阵平移分量并忽略无效值', () => {
    expect(parseTranslateXY('matrix(1, 0, 0, 1, 128.5, 4)')).toEqual({ x: 128.5, y: 4 });
    expect(parseTranslateXY('matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 64, 3, 0, 1)')).toEqual({
      x: 64,
      y: 3,
    });
    expect(parseTranslateXY('none')).toBeNull();
    expect(parseTranslateXY(null)).toBeNull();
  });

  it('applyFloatingIndicator 严格贴合激活项真实宽高与坐标，且静默同步不误杀同终点动画', () => {
    const animateCalls: Keyframe[][] = [];
    const cancelSpy = vi.fn();
    const runningAnim = { playState: 'running', cancel: cancelSpy } as unknown as Animation;
    let currentAnims: Animation[] = [];

    const indicator = {
      style: { width: '', height: '', transform: '', opacity: '' },
      getAnimations: () => currentAnims,
      animate: (frames: Keyframe[]) => {
        animateCalls.push(frames);
        currentAnims = [runningAnim];
        return runningAnim;
      },
    } as unknown as HTMLElement;

    const btnA = {
      isConnected: true,
      offsetLeft: 0,
      offsetTop: 0,
      offsetWidth: 112,
      offsetHeight: 24,
    } as unknown as HTMLElement;
    const btnB = {
      isConnected: true,
      offsetLeft: 116,
      offsetTop: 0,
      offsetWidth: 88,
      offsetHeight: 24,
    } as unknown as HTMLElement;

    // 首次静默就位：只设目标尺寸，不播动画
    applyFloatingIndicator(indicator, null, btnA, { animate: false });
    expect(indicator.style.width).toBe('112px');
    expect(indicator.style.height).toBe('24px');
    expect(indicator.style.transform).toBe('translate3d(0px, 0px, 0)');
    expect(indicator.style.opacity).toBe('1');
    expect(animateCalls).toHaveLength(0);

    // 切换到 B：播放从 A 到 B 的位置与宽度过渡
    applyFloatingIndicator(indicator, btnA, btnB, { animate: true });
    expect(indicator.style.width).toBe('88px');
    expect(indicator.style.transform).toBe('translate3d(116px, 0px, 0)');
    expect(animateCalls).toHaveLength(1);
    expect(animateCalls[0][0]).toEqual({
      transform: 'translate3d(0px, 0px, 0)',
      width: '112px',
      height: '24px',
    });
    expect(animateCalls[0][1]).toEqual({
      transform: 'translate3d(116px, 0px, 0)',
      width: '88px',
      height: '24px',
    });

    // ResizeObserver 滞后静默回调且终点未变：不应 cancel 正在播放的动画
    applyFloatingIndicator(indicator, null, btnB, { animate: false });
    expect(cancelSpy).not.toHaveBeenCalled();

    // 目标卸载或不可见：取消动画并归零宽高与偏移，绝不残留撑大 scrollWidth
    applyFloatingIndicator(indicator, btnB, null, { animate: false });
    expect(cancelSpy).toHaveBeenCalledTimes(1);
    expect(indicator.style.opacity).toBe('0');
    expect(indicator.style.width).toBe('0px');
    expect(indicator.style.height).toBe('0px');
    expect(indicator.style.transform).toBe('translate3d(0px, 0px, 0)');
  });

  it('applyStretchClip 测宽前归零旧宽高，防止窄化后被历史宽度锁死 scrollWidth', () => {
    const indicator = {
      style: { width: '480px', height: '25px', opacity: '1', clipPath: '' },
      getAnimations: () => [],
    } as unknown as HTMLElement;

    // 模拟真实 DOM：容器 scrollWidth 受 indicator 自身历史宽度撑大
    const track = {
      clientWidth: 260,
      clientHeight: 24,
      get scrollWidth() {
        return Math.max(260, Number.parseFloat(indicator.style.width) || 0);
      },
      get scrollHeight() {
        return Math.max(24, Number.parseFloat(indicator.style.height) || 0);
      },
    } as unknown as HTMLElement;

    const active = {
      isConnected: true,
      offsetLeft: 0,
      offsetTop: 0,
      offsetWidth: 120,
      offsetHeight: 24,
    } as unknown as HTMLElement;

    applyStretchClip(track, indicator, null, active, { barOnly: true, animate: false });
    expect(indicator.style.width).toBe('260px');
    expect(indicator.style.clipPath).toBe('inset(0px 140.0px 0px 0.0px round 5px)');
  });

  it('scrollChildIntoViewX 仅在横向溢出且子项越界时调整自身 scrollLeft', () => {
    const scrollToSpy = vi.fn(({ left }: ScrollToOptions) => {
      if (typeof left === 'number') container.scrollLeft = left;
    });
    const container = {
      clientWidth: 200,
      scrollWidth: 420,
      scrollLeft: 0,
      scrollTo: scrollToSpy,
    } as unknown as HTMLElement;

    // 已在可视区域内：不滚动
    const visibleChild = { offsetLeft: 20, offsetWidth: 100 } as unknown as HTMLElement;
    scrollChildIntoViewX(container, visibleChild, { smooth: true });
    expect(scrollToSpy).not.toHaveBeenCalled();

    // 超出右缘：最小幅度向右滚动露出
    const rightChild = { offsetLeft: 260, offsetWidth: 100 } as unknown as HTMLElement;
    scrollChildIntoViewX(container, rightChild, { padding: 8, smooth: true });
    expect(scrollToSpy).toHaveBeenCalledWith({ left: 168, behavior: 'smooth' });
    expect(container.scrollLeft).toBe(168);

    // 超出左缘：静默向左滚回
    const leftChild = { offsetLeft: 10, offsetWidth: 80 } as unknown as HTMLElement;
    scrollChildIntoViewX(container, leftChild, { padding: 8, smooth: false });
    expect(container.scrollLeft).toBe(2);
  });

  it('beginResizeDrag 锁定全局防选字与边界光标，并支持重复 end() 幂等与引用计数清理', () => {
    const dataset: Record<string, string | undefined> = {};
    const removeAllRanges = vi.fn();
    vi.stubGlobal('document', { documentElement: { dataset } });
    vi.stubGlobal('window', {
      getSelection: () => ({ isCollapsed: false, removeAllRanges }),
    });
    try {
      const lock1 = beginResizeDrag('col');
      expect(dataset.resizing).toBe('col');
      expect(removeAllRanges).toHaveBeenCalledTimes(1);

      lock1.setCursor('col-w');
      expect(dataset.resizing).toBe('col-w');

      const lock2 = beginResizeDrag('row');
      expect(dataset.resizing).toBe('row');
      lock2.setCursor('row-n');
      expect(dataset.resizing).toBe('row-n');
      lock2.setCursor('row-s');
      expect(dataset.resizing).toBe('row-s');

      // 先释放 lock1（以及重复调用 end），因 lock2 仍在活动中不应提前清除标记
      lock1.end();
      lock1.end();
      lock1.setCursor('col-e');
      expect(dataset.resizing).toBe('row-s');

      lock2.end();
      expect(dataset.resizing).toBeUndefined();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
