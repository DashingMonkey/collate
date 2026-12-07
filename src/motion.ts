import { useCallback, useEffect, useRef, useState } from 'react';

/**
 * Collate 公共界面动效原语（零外部依赖，纯 GPU transform / clip-path / opacity）。
 *
 * 规则遵循：
 * - 桌面端时长取移动端约 2/3，键盘触发再缩短 25%；
 * - 退场动画统一带 `fill: 'forwards'`，在 `Promise.all(finished)` 后隐藏/卸载并 `cancel()`，杜绝末帧闪回；
 * - 几何（transform / clip-path）与透明度错峰分轨，避免整体缓动曲线在中间 offset 处造成急刹停顿；
 * - 统一响应 `prefers-reduced-motion: reduce`（仅保留约 150ms 纯淡变；常驻审查进度条与呼吸圆点不在此列）。
 */

export const MOTION_EASE = 'cubic-bezier(0.32, 0.72, 0, 1)';
export const MOTION_EASE_GLIDE = 'cubic-bezier(0.4, 0, 0.2, 1)';
export const REDUCED_FADE_MS = 150;

export interface RectSnapshot {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface TriggerOrigin {
  element: HTMLElement | null;
  rect: RectSnapshot;
  timestamp: number;
  viaKeyboard: boolean;
}

export interface FlipOriginDelta {
  dx: number;
  dy: number;
  sx: number;
  sy: number;
}

export interface InsetClipResult {
  clip: string;
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export interface StretchClipFrames {
  startClip: string;
  midClip: string;
  endClip: string;
}

export interface BoxMetrics {
  left: number;
  width: number;
  top: number;
  height: number;
}

export interface CollapsibleGapCompensation {
  prop: 'marginTop' | 'marginBottom';
  px: number;
}

export interface FloatingMenuLayout {
  left: number;
  top?: number;
  bottom?: number;
  width?: number;
  minWidth: number;
  maxWidth: number;
  maxHeight: number;
  placement: 'bottom' | 'top';
  alignRight: boolean;
  transformOrigin: string;
}

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

export function motionDuration(ms: number, viaKeyboard = false): number {
  if (prefersReducedMotion()) return REDUCED_FADE_MS;
  return Math.max(80, Math.round(ms * (viaKeyboard ? 0.75 : 1)));
}

/** `cubic-bezier(0.32, 0.72, 0, 1)` 数值求值，用于 rAF 驱动的可中途折返过渡。 */
export function easeStandard(t: number): number {
  const clamped = Math.max(0, Math.min(1, t));
  const p1x = 0.32;
  const p1y = 0.72;
  const p2x = 0;
  const p2y = 1;
  let u = clamped;
  for (let i = 0; i < 6; i++) {
    const inv = 1 - u;
    const x = 3 * inv * inv * u * p1x + 3 * inv * u * u * p2x + u * u * u;
    const dx = 3 * inv * inv * p1x + 6 * inv * u * (p2x - p1x) + 3 * u * u * (1 - p2x);
    if (Math.abs(dx) < 1e-6) break;
    u = Math.min(1, Math.max(0, u - (x - clamped) / dx));
  }
  const inv = 1 - u;
  return 3 * inv * inv * u * p1y + 3 * inv * u * u * p2y + u * u * u;
}

/** 将浏览器计算样式返回的简写 `inset(...)` 规范化为四值 + `round`，避免跨引擎 WAAPI 插值抖动。 */
export function normalizeInsetClip(raw: string | null | undefined, defaultRadius = '9px'): string | null {
  if (!raw) return null;
  const m = raw.trim().match(/^inset\(([^)]+)\)$/);
  if (!m) return null;
  const [boxPart, radPart] = m[1].split(/\s+round\s+/);
  const v = boxPart.trim().split(/\s+/).filter(Boolean);
  if (v.length === 0) return null;
  const [t, r, b, l] =
    v.length === 1
      ? [v[0], v[0], v[0], v[0]]
      : v.length === 2
        ? [v[0], v[1], v[0], v[1]]
        : v.length === 3
          ? [v[0], v[1], v[2], v[1]]
          : v.slice(0, 4);
  const radius = radPart ? radPart.trim() : defaultRadius;
  return `inset(${t} ${r} ${b} ${l} round ${radius})`;
}

/**
 * 从 `getComputedStyle(el).clipPath` 解析 `inset(...)` 的底边裁剪像素值，
 * 用于展开/收回中途被打断时从当前视觉帧无缝折返。
 */
export function parseClipBottomPx(raw: string | null | undefined, height: number): number {
  const safeH = Math.max(0, height);
  if (!raw || raw === 'none' || safeH <= 0) return 0;
  const match = raw.trim().match(/^inset\(([^)]+)\)$/);
  if (!match) return 0;
  const [boxPart] = match[1].split(/\s+round\s+/);
  const tokens = boxPart.trim().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return 0;
  const bottomToken = tokens.length === 1 ? tokens[0] : tokens.length === 2 ? tokens[0] : tokens[2];
  if (bottomToken.endsWith('%')) {
    const pct = Number.parseFloat(bottomToken);
    if (!Number.isFinite(pct)) return 0;
    return Math.max(0, Math.min(safeH, (pct / 100) * safeH));
  }
  const px = Number.parseFloat(bottomToken);
  if (!Number.isFinite(px)) return 0;
  return Math.max(0, Math.min(safeH, px));
}

export function snapshotRect(
  rect: Pick<DOMRect, 'left' | 'top' | 'right' | 'bottom' | 'width' | 'height'>,
): RectSnapshot {
  return {
    left: rect.left,
    top: rect.top,
    right: rect.right,
    bottom: rect.bottom,
    width: rect.width,
    height: rect.height,
  };
}

export function computeFlipOriginDelta(
  source: Pick<RectSnapshot, 'left' | 'top' | 'width' | 'height'>,
  target: Pick<RectSnapshot, 'left' | 'top' | 'width' | 'height'>,
  minScale = 0.16,
): FlipOriginDelta {
  const safeTargetW = Math.max(1, target.width);
  const safeTargetH = Math.max(1, target.height);
  const dx = source.left + source.width / 2 - (target.left + safeTargetW / 2);
  const dy = source.top + source.height / 2 - (target.top + safeTargetH / 2);
  const sx = Math.max(minScale, Math.min(1, source.width / safeTargetW));
  const sy = Math.max(minScale, Math.min(1, source.height / safeTargetH));
  return { dx, dy, sx, sy };
}

export function computeInsetClip(
  inner: Pick<RectSnapshot, 'top' | 'right' | 'bottom' | 'left'>,
  outer: Pick<RectSnapshot, 'top' | 'right' | 'bottom' | 'left'>,
  radius = '9px',
): InsetClipResult {
  const top = Math.max(0, inner.top - outer.top);
  const right = Math.max(0, outer.right - inner.right);
  const bottom = Math.max(0, outer.bottom - inner.bottom);
  const left = Math.max(0, inner.left - outer.left);
  return {
    clip: `inset(${top.toFixed(1)}px ${right.toFixed(1)}px ${bottom.toFixed(1)}px ${left.toFixed(1)}px round ${radius})`,
    top,
    right,
    bottom,
    left,
  };
}

export function computeStretchClip(
  trackWidth: number,
  trackHeight: number,
  from: BoxMetrics,
  to: BoxMetrics,
  options: { padX?: number; squash?: number; radius?: number; barOnly?: boolean } = {},
): StretchClipFrames {
  const { padX = 0, squash = 0.075, radius = 5, barOnly = false } = options;
  const W = Math.max(1, trackWidth);
  const H = Math.max(1, trackHeight);
  const rightDir = to.left >= from.left;
  const fL = Math.max(0, from.left + padX);
  const fR = Math.max(0, W - (from.left + from.width - padX));
  const tL = Math.max(0, to.left + padX);
  const tR = Math.max(0, W - (to.left + to.width - padX));
  const midL = Math.max(0, rightDir ? fL + (tL - fL) * 0.16 : fL + (tL - fL) * 0.88);
  const midR = Math.max(0, rightDir ? fR + (tR - fR) * 0.88 : fR + (tR - fR) * 0.16);

  if (barOnly) {
    return {
      startClip: `inset(0px ${fR.toFixed(1)}px 0px ${fL.toFixed(1)}px round ${radius}px)`,
      midClip: `inset(0px ${midR.toFixed(1)}px 0px ${midL.toFixed(1)}px round ${radius}px)`,
      endClip: `inset(0px ${tR.toFixed(1)}px 0px ${tL.toFixed(1)}px round ${radius}px)`,
    };
  }

  const sq = Math.max(1.4, to.height * squash);
  const fT = Math.max(0, from.top);
  const fB = Math.max(0, H - (from.top + from.height));
  const tT = Math.max(0, to.top);
  const tB = Math.max(0, H - (to.top + to.height));
  return {
    startClip: `inset(${fT.toFixed(1)}px ${fR.toFixed(1)}px ${fB.toFixed(1)}px ${fL.toFixed(1)}px round ${radius}px)`,
    midClip: `inset(${(tT + sq).toFixed(1)}px ${midR.toFixed(1)}px ${(tB + sq).toFixed(1)}px ${midL.toFixed(1)}px round ${radius}px)`,
    endClip: `inset(${tT.toFixed(1)}px ${tR.toFixed(1)}px ${tB.toFixed(1)}px ${tL.toFixed(1)}px round ${radius}px)`,
  };
}

export function safeAnimate(
  el: Element | null | undefined,
  keyframes: Keyframe[] | PropertyIndexedKeyframes,
  options: KeyframeAnimationOptions,
): Animation | null {
  if (!el || typeof (el as HTMLElement).animate !== 'function') return null;
  try {
    return (el as HTMLElement).animate(keyframes, options);
  } catch {
    return null;
  }
}

export function cancelAnimations(anims: ReadonlyArray<Animation | null | undefined>): void {
  for (const anim of anims) {
    try {
      anim?.cancel();
    } catch {
      /* 忽略已终止的动画异常 */
    }
  }
}

export function finishAnimations(anims: ReadonlyArray<Animation | null | undefined>): Promise<void> {
  const active = anims.filter((a): a is Animation => Boolean(a));
  if (active.length === 0) return Promise.resolve();
  return Promise.all(active.map((a) => a.finished)).then(
    () => undefined,
    () => undefined,
  );
}

/* =========================================================================
   全局交互来源追踪：在 macOS WKWebView 中点击按钮不会更新 activeElement，
   因此通过被动事件记录最近一次点击/键盘触发的控件矩形，供弹窗展开与键盘提速使用。
   ========================================================================= */

const INTERACTIVE_SELECTOR =
  'button, a, [role="button"], [role="menuitem"], [role="option"], [role="tab"], [tabindex]';

let lastOrigin: TriggerOrigin | null = null;
let lastInputModality: 'pointer' | 'keyboard' = 'pointer';
let trackerInstalled = false;

function recordOrigin(target: EventTarget | null, viaKeyboard: boolean): void {
  if (!(target instanceof Element)) return;
  const el =
    target.closest<HTMLElement>(INTERACTIVE_SELECTOR) ?? (target instanceof HTMLElement ? target : null);
  if (!el) return;
  const rect = el.getBoundingClientRect();
  if (rect.width <= 0 && rect.height <= 0) return;
  lastOrigin = {
    element: el,
    rect: snapshotRect(rect),
    timestamp: performance.now(),
    viaKeyboard,
  };
}

export function ensureInteractionTracker(): void {
  if (trackerInstalled || typeof document === 'undefined') return;
  trackerInstalled = true;
  document.addEventListener(
    'pointerdown',
    (e) => {
      lastInputModality = 'pointer';
      recordOrigin(e.target, false);
    },
    { capture: true, passive: true },
  );
  document.addEventListener(
    'keydown',
    (e) => {
      if (!['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) {
        lastInputModality = 'keyboard';
      }
      if (e.key === 'Enter' || e.key === ' ' || e.key === 'Escape' || e.key.startsWith('Arrow')) {
        recordOrigin(document.activeElement ?? e.target, true);
      }
    },
    { capture: true, passive: true },
  );
}

/** 最近一次交互是否为键盘导航（用于避免鼠标操作后出现突兀的焦点框，同时保留完整键盘可达性）。 */
export function isKeyboardModality(): boolean {
  ensureInteractionTracker();
  return lastInputModality === 'keyboard';
}

/** 获取最近 `maxAgeMs` 毫秒内交互触发的控件位置与输入方式。 */
export function getRecentTriggerOrigin(maxAgeMs = 700): TriggerOrigin | null {
  ensureInteractionTracker();
  if (lastOrigin && performance.now() - lastOrigin.timestamp <= maxAgeMs) {
    if (lastOrigin.element?.isConnected) {
      const liveRect = lastOrigin.element.getBoundingClientRect();
      if (liveRect.width > 0 || liveRect.height > 0) {
        return { ...lastOrigin, rect: snapshotRect(liveRect) };
      }
    }
    return lastOrigin;
  }
  const active = typeof document !== 'undefined' ? document.activeElement : null;
  if (active instanceof HTMLElement && active !== document.body) {
    const rect = active.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) {
      return { element: active, rect: snapshotRect(rect), timestamp: performance.now(), viaKeyboard: true };
    }
  }
  return null;
}

export function wasRecentKeyboardInput(maxAgeMs = 500): boolean {
  ensureInteractionTracker();
  return Boolean(
    lastOrigin && lastOrigin.viaKeyboard && performance.now() - lastOrigin.timestamp <= maxAgeMs,
  );
}

/**
 * 延迟卸载状态机：关闭时保持组件挂载以播放退场动画，结束后调用 `finishExit` 真正卸载；
 * 退场中途重新打开时立即取消退场，保持 100% 可打断。
 */
export function usePresence(
  open: boolean,
  fallbackExitMs = 260,
): {
  mounted: boolean;
  closing: boolean;
  finishExit: () => void;
} {
  const [mounted, setMounted] = useState(open);
  const timerRef = useRef<number | null>(null);

  if (open && !mounted) {
    setMounted(true);
  }

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const finishExit = useCallback(() => {
    clearTimer();
    setMounted(false);
  }, [clearTimer]);

  useEffect(() => {
    if (open) {
      clearTimer();
      setMounted(true);
      return;
    }
    if (!mounted) return;
    clearTimer();
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      setMounted(false);
    }, fallbackExitMs);
    return clearTimer;
  }, [open, mounted, fallbackExitMs, clearTimer]);

  return { mounted: open || mounted, closing: !open && mounted, finishExit };
}

/** 为下拉菜单 / 浮层播放统一的角点展开、选项错峰与 `fill: 'forwards'` 退场动画。 */
export function animatePopoverEnter(
  menu: HTMLElement | null,
  options: {
    viaKeyboard?: boolean;
    originX?: number;
    originY?: number;
    itemSelector?: string;
    duration?: number;
  } = {},
): Animation[] {
  if (!menu) return [];
  const { viaKeyboard = false, originX = 0, originY = -6, itemSelector, duration = 220 } = options;
  const anims: Animation[] = [];
  if (prefersReducedMotion()) {
    const a = safeAnimate(menu, [{ opacity: 0 }, { opacity: 1 }], {
      duration: REDUCED_FADE_MS,
      easing: 'ease',
    });
    if (a) anims.push(a);
    return anims;
  }
  const total = motionDuration(duration, viaKeyboard);
  const a = safeAnimate(
    menu,
    [
      { opacity: 0, transform: `translate3d(${originX}px, ${originY}px, 0) scale(0.92)` },
      { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
    ],
    { duration: total, easing: MOTION_EASE },
  );
  if (a) anims.push(a);

  if (itemSelector) {
    const items = menu.querySelectorAll<HTMLElement>(itemSelector);
    const maxStagger = Math.min(items.length, 6);
    for (let i = 0; i < maxStagger; i++) {
      const ia = safeAnimate(
        items[i],
        [
          { opacity: 0, transform: 'translate3d(0, -4px, 0)' },
          { opacity: 1, transform: 'translate3d(0, 0, 0)' },
        ],
        {
          duration: motionDuration(155, viaKeyboard),
          delay: Math.round((50 + i * 24) * (viaKeyboard ? 0.75 : 1)),
          easing: MOTION_EASE,
          fill: 'backwards',
        },
      );
      if (ia) anims.push(ia);
    }
  }
  return anims;
}

export function animatePopoverExit(
  menu: HTMLElement | null,
  options: {
    viaKeyboard?: boolean;
    originX?: number;
    originY?: number;
    duration?: number;
  } = {},
): Animation[] {
  if (!menu) return [];
  const { viaKeyboard = false, originX = 0, originY = -5, duration = 175 } = options;
  if (prefersReducedMotion()) {
    const a = safeAnimate(menu, [{ opacity: 1 }, { opacity: 0 }], {
      duration: REDUCED_FADE_MS,
      easing: 'ease',
      fill: 'forwards',
    });
    return a ? [a] : [];
  }
  const a = safeAnimate(
    menu,
    [
      { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
      { opacity: 0, transform: `translate3d(${originX}px, ${originY}px, 0) scale(0.92)` },
    ],
    { duration: motionDuration(duration, viaKeyboard), easing: MOTION_EASE, fill: 'forwards' },
  );
  return a ? [a] : [];
}

function isFlowSiblingElement(el: Element | null): boolean {
  if (!el) return false;
  if ((el as HTMLElement).hidden) return false;
  if (typeof window === 'undefined' || typeof window.getComputedStyle !== 'function') return true;
  const cs = window.getComputedStyle(el);
  if (cs.display === 'none') return false;
  if (cs.position === 'absolute' || cs.position === 'fixed') return false;
  return true;
}

/**
 * 检测折叠容器所在的父级是否为纵向 Flex / Grid 且存在 `row-gap`：
 * 若存在可见兄弟节点，闭合帧用负向 `margin-top` / `margin-bottom` 精确抵消父级多出的单份 `gap`，
 * 杜绝挂载/卸载瞬间产生的空白跳变。
 */
export function detectCollapsibleGapCompensation(el: HTMLElement | null): CollapsibleGapCompensation | null {
  const parent = el?.parentElement;
  if (!el || !parent || typeof window === 'undefined' || typeof window.getComputedStyle !== 'function') {
    return null;
  }
  const pcs = window.getComputedStyle(parent);
  const isColFlex =
    (pcs.display === 'flex' || pcs.display === 'inline-flex') &&
    (pcs.flexDirection === 'column' || pcs.flexDirection === 'column-reverse');
  const isGrid = pcs.display === 'grid' || pcs.display === 'inline-grid';
  if (!isColFlex && !isGrid) return null;

  const gap = Number.parseFloat(pcs.rowGap);
  if (!Number.isFinite(gap) || gap <= 0) return null;

  const isReversed = isColFlex && pcs.flexDirection === 'column-reverse';
  let hasPrev = false;
  for (let cur = el.previousElementSibling; cur; cur = cur.previousElementSibling) {
    if (isFlowSiblingElement(cur)) {
      hasPrev = true;
      break;
    }
  }
  let hasNext = false;
  for (let cur = el.nextElementSibling; cur; cur = cur.nextElementSibling) {
    if (isFlowSiblingElement(cur)) {
      hasNext = true;
      break;
    }
  }
  if (!hasPrev && !hasNext) return null;
  if (isReversed) {
    return hasNext ? { prop: 'marginTop', px: gap } : { prop: 'marginBottom', px: gap };
  }
  return hasPrev ? { prop: 'marginTop', px: gap } : { prop: 'marginBottom', px: gap };
}

/**
 * 为折叠面板播放可中途折返的展开/收起动画：
 * - 外层负责高度与可选父级 `row-gap` 负边距补偿，收起带 `fill: 'forwards'` 杜绝末帧闪回；
 * - 内层错峰淡变 + 轻微 4px 纵向滑入/收束，避免透明度与高度同步在曲线中段发闷；
 * - `prefers-reduced-motion: reduce` 降级为 150ms 纯淡变。
 */
export function animateCollapsible(
  outer: HTMLElement | null,
  inner: HTMLElement | null,
  open: boolean,
  options: {
    duration?: number;
    viaKeyboard?: boolean;
    gap?: CollapsibleGapCompensation | null;
    fromHeight?: number | null;
    fromMargin?: number | null;
    fromOpacity?: number | null;
  } = {},
): Animation[] {
  if (!outer || !inner) return [];
  const { duration, viaKeyboard = false, gap = null, fromHeight, fromMargin, fromOpacity } = options;

  if (prefersReducedMotion()) {
    const startOp =
      fromOpacity !== null && fromOpacity !== undefined && Number.isFinite(fromOpacity)
        ? Math.max(0, Math.min(1, fromOpacity))
        : open
          ? 0
          : 1;
    const endOp = open ? 1 : 0;
    const a = safeAnimate(inner, [{ opacity: startOp }, { opacity: endOp }], {
      duration: REDUCED_FADE_MS,
      easing: 'ease',
      ...(open ? {} : { fill: 'forwards' }),
    });
    return a ? [a] : [];
  }

  const fullHeight = Math.max(0, inner.getBoundingClientRect().height);
  if (fullHeight <= 0) return [];

  const startHeight =
    fromHeight !== null && fromHeight !== undefined && Number.isFinite(fromHeight)
      ? Math.max(0, Math.min(fullHeight, fromHeight))
      : open
        ? 0
        : fullHeight;
  const endHeight = open ? fullHeight : 0;

  const startOpacity =
    fromOpacity !== null && fromOpacity !== undefined && Number.isFinite(fromOpacity)
      ? Math.max(0, Math.min(1, fromOpacity))
      : open
        ? 0
        : 1;
  const endOpacity = open ? 1 : 0;

  const ratio = Math.abs(endHeight - startHeight) / fullHeight;
  if (ratio < 0.01 && Math.abs(endOpacity - startOpacity) < 0.01) return [];

  const baseMs = duration ?? (open ? 200 : 175);
  const scaledMs =
    ratio < 0.99 ? Math.max(95, Math.round(baseMs * Math.sqrt(Math.max(0.08, ratio)))) : baseMs;
  const total = motionDuration(scaledMs, viaKeyboard);

  const outerStart: Keyframe = { height: `${startHeight.toFixed(1)}px` };
  const outerEnd: Keyframe = { height: `${endHeight.toFixed(1)}px` };
  if (gap && gap.px > 0) {
    const closedMargin = -gap.px;
    const startMargin =
      fromMargin !== null && fromMargin !== undefined && Number.isFinite(fromMargin)
        ? Math.max(closedMargin, Math.min(0, fromMargin))
        : open
          ? closedMargin
          : 0;
    const endMargin = open ? 0 : closedMargin;
    outerStart[gap.prop] = `${startMargin.toFixed(1)}px`;
    outerEnd[gap.prop] = `${endMargin.toFixed(1)}px`;
  }

  const anims: Animation[] = [];
  const outerAnim = safeAnimate(outer, [outerStart, outerEnd], {
    duration: total,
    easing: MOTION_EASE,
    ...(open ? {} : { fill: 'forwards' }),
  });
  if (outerAnim) anims.push(outerAnim);

  const startShiftY = -4 * (1 - startHeight / fullHeight);
  const endShiftY = open ? 0 : -4;
  const moveAnim = safeAnimate(
    inner,
    [
      { transform: `translate3d(0, ${startShiftY.toFixed(1)}px, 0)` },
      { transform: `translate3d(0, ${endShiftY.toFixed(1)}px, 0)` },
    ],
    {
      duration: total,
      easing: MOTION_EASE,
      ...(open ? {} : { fill: 'forwards' }),
    },
  );
  if (moveAnim) anims.push(moveAnim);

  const fadeDelay = open && startOpacity <= 0.05 ? Math.round(total * 0.12) : 0;
  const fadeDur = open ? Math.max(70, Math.round(total * 0.72)) : Math.max(60, Math.round(total * 0.62));
  const fadeAnim = safeAnimate(inner, [{ opacity: startOpacity }, { opacity: endOpacity }], {
    delay: fadeDelay,
    duration: fadeDur,
    easing: 'ease-out',
    fill: open ? 'backwards' : 'forwards',
  });
  if (fadeAnim) anims.push(fadeAnim);

  return anims;
}

/** 从 `getComputedStyle(el).transform` 解析 `matrix(...)` / `matrix3d(...)` 的平移分量，供中途打断无缝折返。 */
export function parseTranslateXY(raw: string | null | undefined): { x: number; y: number } | null {
  if (!raw || raw === 'none') return null;
  const trimmed = raw.trim();
  const m2d = trimmed.match(/^matrix\(([^)]+)\)$/);
  if (m2d) {
    const parts = m2d[1].split(',').map((s) => Number.parseFloat(s.trim()));
    if (parts.length === 6 && Number.isFinite(parts[4]) && Number.isFinite(parts[5])) {
      return { x: parts[4], y: parts[5] };
    }
    return null;
  }
  const m3d = trimmed.match(/^matrix3d\(([^)]+)\)$/);
  if (m3d) {
    const parts = m3d[1].split(',').map((s) => Number.parseFloat(s.trim()));
    if (parts.length === 16 && Number.isFinite(parts[12]) && Number.isFinite(parts[13])) {
      return { x: parts[12], y: parts[13] };
    }
    return null;
  }
  return null;
}

/** 驱动拉伸底线/纯色指示条（如设置页签 2px 底线），测宽前归零旧尺寸避免污染滚动容器 `scrollWidth`。 */
export function applyStretchClip(
  track: HTMLElement,
  indicator: HTMLElement,
  from: HTMLElement | null,
  to: HTMLElement | null,
  options: { padX?: number; squash?: number; radius?: number; barOnly?: boolean; animate?: boolean } = {},
): void {
  const { padX = 0, squash = 0.075, radius = 5, barOnly = false, animate = true } = options;
  if (typeof indicator.getAnimations === 'function') {
    cancelAnimations(indicator.getAnimations());
  }
  if (!to || to.offsetWidth <= 0) {
    indicator.style.opacity = '0';
    indicator.style.width = '0px';
    if (!barOnly) indicator.style.height = '0px';
    return;
  }
  // 先归零指示器自身尺寸再测量容器，防止历史最大宽高反过来撑大 track.scrollWidth / scrollHeight。
  indicator.style.width = '0px';
  if (!barOnly) indicator.style.height = '0px';
  const trackW = Math.max(track.clientWidth, track.scrollWidth) || 1;
  const trackH = Math.max(track.clientHeight, track.scrollHeight) || 1;
  const toMetrics: BoxMetrics = {
    left: to.offsetLeft,
    width: to.offsetWidth,
    top: to.offsetTop,
    height: to.offsetHeight,
  };
  const validFrom = from && from.isConnected && from.offsetWidth > 0 ? from : null;
  const fromMetrics: BoxMetrics = validFrom
    ? {
        left: validFrom.offsetLeft,
        width: validFrom.offsetWidth,
        top: validFrom.offsetTop,
        height: validFrom.offsetHeight,
      }
    : toMetrics;

  const { startClip, midClip, endClip } = computeStretchClip(trackW, trackH, fromMetrics, toMetrics, {
    padX,
    squash,
    radius,
    barOnly,
  });

  indicator.style.width = `${trackW}px`;
  if (!barOnly) indicator.style.height = `${trackH}px`;
  indicator.style.opacity = '1';
  indicator.style.clipPath = endClip;

  if (!animate || !validFrom || validFrom === to) return;

  if (prefersReducedMotion()) {
    safeAnimate(indicator, [{ opacity: 0.45 }, { opacity: 1 }], {
      duration: REDUCED_FADE_MS,
      easing: 'ease',
    });
    return;
  }

  safeAnimate(
    indicator,
    [
      { clipPath: startClip, offset: 0 },
      { clipPath: midClip, offset: 0.42 },
      { clipPath: endClip, offset: 1 },
    ],
    { duration: 275, easing: MOTION_EASE },
  );
}

/**
 * 贴合激活项真实尺寸的滑动胶囊指示器（对标 Mantine FloatingIndicator / Base UI Tabs.Indicator / Zag.js）：
 * - 指示器宽高严格等于目标按钮的 `offsetWidth × offsetHeight`，以 `translate3d(offsetLeft, offsetTop, 0)` 定位；
 * - 永远落在激活按钮边界内，绝不撑大可横向滚动容器的 `scrollWidth` / `scrollHeight`；
 * - 四边 `1px` 边框、圆角与阴影完整呈现，无 `clip-path` 裁边或 `scaleX` 边框畸变；
 * - 首次挂载与 `ResizeObserver` 同步静默就位，仅切换激活项时播放平滑过渡并支持中途打断无缝折返。
 */
export function applyFloatingIndicator(
  indicator: HTMLElement,
  from: HTMLElement | null,
  to: HTMLElement | null,
  options: { animate?: boolean; duration?: number; viaKeyboard?: boolean } = {},
): void {
  const { animate = true, duration = 220, viaKeyboard = false } = options;
  const activeAnims = typeof indicator.getAnimations === 'function' ? indicator.getAnimations() : [];
  const hasRunningAnim = activeAnims.some((a) => a.playState === 'running');

  let interruptedStart: BoxMetrics | null = null;
  if (
    animate &&
    hasRunningAnim &&
    typeof window !== 'undefined' &&
    typeof window.getComputedStyle === 'function'
  ) {
    const cs = window.getComputedStyle(indicator);
    const pt = parseTranslateXY(cs.transform);
    const w = Number.parseFloat(cs.width);
    const h = Number.parseFloat(cs.height);
    if (pt && Number.isFinite(w) && Number.isFinite(h) && w > 0 && h > 0) {
      interruptedStart = { left: pt.x, top: pt.y, width: w, height: h };
    }
  }

  if (!to || !to.isConnected || to.offsetWidth <= 0 || to.offsetHeight <= 0) {
    cancelAnimations(activeAnims);
    indicator.style.opacity = '0';
    indicator.style.width = '0px';
    indicator.style.height = '0px';
    indicator.style.transform = 'translate3d(0px, 0px, 0)';
    return;
  }

  const toMetrics: BoxMetrics = {
    left: to.offsetLeft,
    top: to.offsetTop,
    width: to.offsetWidth,
    height: to.offsetHeight,
  };
  const targetWidth = `${toMetrics.width}px`;
  const targetHeight = `${toMetrics.height}px`;
  const targetTransform = `translate3d(${toMetrics.left}px, ${toMetrics.top}px, 0)`;

  // 静默同步（如 ResizeObserver 滞后上报切换当帧因字重变化导致的按钮微调）时，
  // 若目标几何已与正在播放动画的终点完全一致，直接保留当前过渡避免误杀动画。
  if (
    !animate &&
    hasRunningAnim &&
    indicator.style.opacity === '1' &&
    indicator.style.width === targetWidth &&
    indicator.style.height === targetHeight &&
    indicator.style.transform === targetTransform
  ) {
    return;
  }

  cancelAnimations(activeAnims);

  indicator.style.width = targetWidth;
  indicator.style.height = targetHeight;
  indicator.style.transform = targetTransform;
  indicator.style.opacity = '1';

  const validFrom = from && from.isConnected && from.offsetWidth > 0 && from.offsetHeight > 0 ? from : null;
  const startMetrics: BoxMetrics | null =
    interruptedStart ??
    (validFrom && validFrom !== to
      ? {
          left: validFrom.offsetLeft,
          top: validFrom.offsetTop,
          width: validFrom.offsetWidth,
          height: validFrom.offsetHeight,
        }
      : null);

  if (!animate || !startMetrics) return;

  const unchanged =
    Math.abs(startMetrics.left - toMetrics.left) < 0.5 &&
    Math.abs(startMetrics.top - toMetrics.top) < 0.5 &&
    Math.abs(startMetrics.width - toMetrics.width) < 0.5 &&
    Math.abs(startMetrics.height - toMetrics.height) < 0.5;
  if (unchanged) return;

  if (prefersReducedMotion()) {
    safeAnimate(indicator, [{ opacity: 0.45 }, { opacity: 1 }], {
      duration: REDUCED_FADE_MS,
      easing: 'ease',
    });
    return;
  }

  safeAnimate(
    indicator,
    [
      {
        transform: `translate3d(${startMetrics.left}px, ${startMetrics.top}px, 0)`,
        width: `${startMetrics.width}px`,
        height: `${startMetrics.height}px`,
      },
      {
        transform: `translate3d(${toMetrics.left}px, ${toMetrics.top}px, 0)`,
        width: `${toMetrics.width}px`,
        height: `${toMetrics.height}px`,
      },
    ],
    { duration: motionDuration(duration, viaKeyboard), easing: MOTION_EASE },
  );
}

/**
 * 视口碰撞感知浮层定位（对标 Floating UI 的 flip + shift + size 与 VS Code ContextView）：
 * 保证下拉菜单永远不超出窗口左右/上下边界，且在底部空间不足时自动上翻并约束最大高度。
 */
export function computeFloatingMenuLayout(
  trigger: Pick<RectSnapshot, 'left' | 'right' | 'top' | 'bottom' | 'width'>,
  viewport: { width: number; height: number },
  measured: { width: number; height: number },
  options: {
    align?: 'left' | 'right';
    matchTriggerWidth?: boolean;
    minWidth?: number;
    maxWidth?: number;
    maxHeight?: number;
    gap?: number;
    margin?: number;
  } = {},
): FloatingMenuLayout {
  const {
    align = 'left',
    matchTriggerWidth = false,
    minWidth: optMinW = 0,
    maxWidth: optMaxW = 360,
    maxHeight: optMaxH = 280,
    gap = 4,
    margin = 8,
  } = options;

  const vw = Math.max(120, viewport.width);
  const vh = Math.max(120, viewport.height);
  const viewportMaxW = Math.max(80, vw - margin * 2);
  const maxWidth = matchTriggerWidth
    ? Math.min(Math.max(80, trigger.width), viewportMaxW)
    : Math.min(optMaxW, viewportMaxW);
  const minWidth = matchTriggerWidth ? maxWidth : Math.min(Math.max(trigger.width, optMinW), maxWidth);
  const effectiveWidth = matchTriggerWidth
    ? maxWidth
    : Math.max(minWidth, Math.min(measured.width || minWidth, maxWidth));

  const alignRight = align === 'right';
  const preferredLeft = alignRight ? trigger.right - effectiveWidth : trigger.left;
  const left = Math.max(margin, Math.min(preferredLeft, vw - effectiveWidth - margin));

  const spaceBelow = Math.max(0, vh - trigger.bottom - gap - margin);
  const spaceAbove = Math.max(0, trigger.top - gap - margin);
  const desiredHeight = Math.min(optMaxH, measured.height > 0 ? measured.height : optMaxH);
  const flipTop = desiredHeight > spaceBelow && spaceAbove > spaceBelow;
  const placement: 'bottom' | 'top' = flipTop ? 'top' : 'bottom';
  const availableSpace = flipTop ? spaceAbove : spaceBelow;
  const maxHeight = Math.max(96, Math.min(optMaxH, availableSpace || optMaxH));

  const originX =
    alignRight || left + effectiveWidth / 2 < trigger.left + trigger.width / 2 ? 'right' : 'left';
  const transformOrigin = `${placement === 'top' ? 'bottom' : 'top'} ${originX}`;

  return {
    left: Math.round(left),
    ...(placement === 'top'
      ? { bottom: Math.round(Math.max(margin, vh - trigger.top + gap)) }
      : { top: Math.round(Math.max(margin, trigger.bottom + gap)) }),
    ...(matchTriggerWidth ? { width: Math.round(maxWidth) } : {}),
    minWidth: Math.round(minWidth),
    maxWidth: Math.round(maxWidth),
    maxHeight: Math.round(maxHeight),
    placement,
    alignRight: originX === 'right',
    transformOrigin,
  };
}

/** 仅在容器自身内部垂直滚动定位子项，绝不调用 `scrollIntoView()` 以防把整页或 `overflow: hidden` 祖先横向挤走。 */
export function scrollChildIntoView(container: HTMLElement | null, child: HTMLElement | null): void {
  if (!container || !child) return;
  const top = child.offsetTop;
  const bottom = top + child.offsetHeight;
  if (top < container.scrollTop) {
    container.scrollTop = top;
  } else if (bottom > container.scrollTop + container.clientHeight) {
    container.scrollTop = bottom - container.clientHeight;
  }
}

/** 仅在容器自身内部水平滚动露出子项，绝不调用原生 `scrollIntoView()` 影响外层容器。 */
export function scrollChildIntoViewX(
  container: HTMLElement | null,
  child: HTMLElement | null,
  options: { padding?: number; smooth?: boolean } = {},
): void {
  if (!container || !child) return;
  const viewW = container.clientWidth;
  if (viewW <= 0 || container.scrollWidth <= viewW) return;
  const { padding = 8, smooth = true } = options;
  const left = child.offsetLeft;
  const right = left + child.offsetWidth;
  const maxScroll = Math.max(0, container.scrollWidth - viewW);
  const pad = child.offsetWidth + padding * 2 <= viewW ? padding : 0;
  let nextLeft: number | null = null;
  if (left - pad < container.scrollLeft) {
    nextLeft = Math.max(0, left - pad);
  } else if (right + pad > container.scrollLeft + viewW) {
    nextLeft = Math.min(maxScroll, right + pad - viewW);
  }
  if (nextLeft === null || Math.abs(nextLeft - container.scrollLeft) < 0.5) return;
  if (smooth && !prefersReducedMotion() && typeof container.scrollTo === 'function') {
    container.scrollTo({ left: nextLeft, behavior: 'smooth' });
  } else {
    container.scrollLeft = nextLeft;
  }
}

/* Portal 逻辑归属映射（类似 Radix / Floating UI FloatingTree），用于嵌套浮层外部点击判定。 */
const portalOwnerMap = new WeakMap<HTMLElement, HTMLElement>();

export function registerPortalOwner(portalEl: HTMLElement | null, ownerEl: HTMLElement | null): void {
  if (!portalEl) return;
  if (ownerEl) portalOwnerMap.set(portalEl, ownerEl);
  else portalOwnerMap.delete(portalEl);
}

export function containsWithPortals(container: HTMLElement | null, target: Node | null): boolean {
  if (!container || !target) return false;
  if (container.contains(target)) return true;
  let el: HTMLElement | null = target instanceof HTMLElement ? target : target.parentElement;
  while (el) {
    const owner = portalOwnerMap.get(el);
    if (owner) {
      if (container.contains(owner)) return true;
      el = owner;
      continue;
    }
    el = el.parentElement;
  }
  return false;
}

export type ResizeDragCursor = 'col' | 'row' | 'col-e' | 'col-w' | 'row-n' | 'row-s';

let activeResizeDragCount = 0;

/**
 * 拖拽调整尺寸期间的全局交互锁（参考 VS Code sash.ts 与 react-resizable-panels）：
 * - 在根节点挂 `data-resizing`，通过全局样式施加 `user-select: none` / `-webkit-user-select: none` 与锁定光标；
 * - 支持在触达边界时切换单向箭头光标（`col-e` / `col-w` / `row-n` / `row-s`），并在结束后或异常中断时安全恢复。
 */
export function beginResizeDrag(initialCursor: ResizeDragCursor = 'col'): {
  setCursor: (cursor: ResizeDragCursor) => void;
  end: () => void;
} {
  if (typeof document === 'undefined') {
    return { setCursor: () => {}, end: () => {} };
  }
  activeResizeDragCount += 1;
  document.documentElement.dataset.resizing = initialCursor;
  try {
    const sel = window.getSelection?.();
    if (sel && !sel.isCollapsed) sel.removeAllRanges();
  } catch {
    /* 忽略不支持 Selection 的环境 */
  }
  let ended = false;
  return {
    setCursor(cursor) {
      if (ended) return;
      if (document.documentElement.dataset.resizing !== cursor) {
        document.documentElement.dataset.resizing = cursor;
      }
    },
    end() {
      if (ended) return;
      ended = true;
      activeResizeDragCount = Math.max(0, activeResizeDragCount - 1);
      if (activeResizeDragCount === 0) {
        delete document.documentElement.dataset.resizing;
      }
    },
  };
}
