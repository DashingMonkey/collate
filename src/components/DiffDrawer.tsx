import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { PreviewTarget } from '../../shared/types';
import {
  MOTION_EASE,
  REDUCED_FADE_MS,
  beginResizeDrag,
  cancelAnimations,
  finishAnimations,
  isKeyboardModality,
  prefersReducedMotion,
  safeAnimate,
} from '../motion';
import { clampDiffDrawerRatio, stepDiffDrawerRatio } from '../workbench';
import { Preview } from './Preview';

export function DiffDrawer({
  target,
  close,
  open,
}: {
  target: PreviewTarget | null;
  close: () => void;
  open: (target: PreviewTarget) => void;
}) {
  const { t } = useTranslation('workbench');
  const [retained, setRetained] = useState(target);
  /** 占当前可用工作台宽度的比例（默认 1 即自适应填满工作台，随主窗口缩放同步变宽，双击拖拽条可一键重置）。 */
  const [ratio, setRatio] = useState(1);
  const layerRef = useRef<HTMLDivElement>(null);
  const backdropRef = useRef<HTMLButtonElement>(null);
  const floatRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const openedByKeyboardRef = useRef(false);
  const wasOpenRef = useRef(Boolean(target));
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);
  const activeDragCleanupRef = useRef<(() => void) | null>(null);

  if (target && target !== retained) {
    setRetained(target);
  }

  useEffect(() => {
    const isOpen = Boolean(target);
    if (isOpen && !wasOpenRef.current) {
      openedByKeyboardRef.current = isKeyboardModality();
      previousFocusRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
    } else if (!isOpen && wasOpenRef.current) {
      activeDragCleanupRef.current?.();
      const previous = previousFocusRef.current;
      previousFocusRef.current = null;
      const focusInsideOrBody =
        layerRef.current?.contains(document.activeElement) || document.activeElement === document.body;
      const shouldRestore =
        openedByKeyboardRef.current ||
        isKeyboardModality() ||
        previous instanceof HTMLInputElement ||
        previous instanceof HTMLTextAreaElement;
      if (focusInsideOrBody && shouldRestore && previous?.isConnected) {
        window.requestAnimationFrame(() => {
          if (previous.isConnected) previous.focus({ preventScroll: true });
        });
      }
    }
    wasOpenRef.current = isOpen;
  }, [target]);

  const displayed = target ?? retained;
  const origin = displayed?.origin ?? 'right';
  const isOpen = Boolean(target);
  const hasDisplayed = Boolean(displayed);

  // WAAPI 驱动的可中途打断抽屉开合：捕获实时 transform / opacity，彻底替换 CSS keyframes 与 220ms 硬编码超时。
  useLayoutEffect(() => {
    if (!hasDisplayed) return;
    const backdrop = backdropRef.current;
    const panel = floatRef.current;
    if (!backdrop || !panel) return;

    const myGen = ++genRef.current;
    const reduced = prefersReducedMotion();
    const shiftX = origin === 'left' ? -24 : 24;
    const prevRunning = animsRef.current.length > 0;
    const curPanelTf = prevRunning ? getComputedStyle(panel).transform : 'none';
    const curPanelOp = prevRunning ? parseFloat(getComputedStyle(panel).opacity) : NaN;
    const curBackdropOp = prevRunning ? parseFloat(getComputedStyle(backdrop).opacity) : NaN;

    cancelAnimations(animsRef.current);
    animsRef.current = [];

    if (isOpen) {
      const fromBackdropOp = Number.isFinite(curBackdropOp) ? curBackdropOp : 0;
      const fromPanelOp = Number.isFinite(curPanelOp) ? curPanelOp : 0;
      const fromPanelTf = curPanelTf !== 'none' ? curPanelTf : `translate3d(${shiftX}px, 0, 0)`;
      const active: Animation[] = [];
      const bA = safeAnimate(backdrop, [{ opacity: fromBackdropOp }, { opacity: 1 }], {
        duration: reduced ? REDUCED_FADE_MS : 200,
        easing: 'ease-out',
      });
      const pA = safeAnimate(
        panel,
        reduced
          ? [{ opacity: fromPanelOp }, { opacity: 1 }]
          : [
              { opacity: fromPanelOp, transform: fromPanelTf },
              { opacity: 1, transform: 'translate3d(0, 0, 0)' },
            ],
        { duration: reduced ? REDUCED_FADE_MS : 230, easing: MOTION_EASE },
      );
      if (bA) active.push(bA);
      if (pA) active.push(pA);
      animsRef.current = active;
      void finishAnimations(active).then(() => {
        if (genRef.current === myGen) animsRef.current = [];
      });
      return;
    }

    const fromBackdropOp = Number.isFinite(curBackdropOp) ? curBackdropOp : 1;
    const fromPanelOp = Number.isFinite(curPanelOp) ? curPanelOp : 1;
    const fromPanelTf = curPanelTf !== 'none' ? curPanelTf : 'translate3d(0, 0, 0)';
    const active: Animation[] = [];
    const bA = safeAnimate(backdrop, [{ opacity: fromBackdropOp }, { opacity: 0 }], {
      duration: reduced ? REDUCED_FADE_MS : 185,
      easing: 'ease-out',
      fill: 'forwards',
    });
    const pA = safeAnimate(
      panel,
      reduced
        ? [{ opacity: fromPanelOp }, { opacity: 0 }]
        : [
            { opacity: fromPanelOp, transform: fromPanelTf },
            { opacity: 0, transform: `translate3d(${shiftX}px, 0, 0)` },
          ],
      { duration: reduced ? REDUCED_FADE_MS : 195, easing: MOTION_EASE, fill: 'forwards' },
    );
    if (bA) active.push(bA);
    if (pA) active.push(pA);
    animsRef.current = active;

    const done = () => {
      if (genRef.current !== myGen) return;
      animsRef.current = [];
      setRetained(null);
    };
    if (active.length === 0) done();
    else void finishAnimations(active).then(done);
  }, [isOpen, hasDisplayed, origin]);

  // 仅在组件真正卸载时取消在途动画与拖拽锁，不在上方 useLayoutEffect 的 cleanup 里取消，以保持开合中途打断的实时位置读取。
  useEffect(() => {
    return () => {
      activeDragCleanupRef.current?.();
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
    };
  }, []);

  const measureAvailableWidth = () => {
    const layer = layerRef.current;
    const workbench = layer?.parentElement?.querySelector<HTMLElement>('.workbench');
    if (workbench) {
      const w = workbench.getBoundingClientRect().width - 16;
      if (w > 0) return w;
    }
    const layerW = layer?.getBoundingClientRect().width ?? window.innerWidth;
    const hidden = Boolean(layer?.parentElement?.classList.contains('hidden'));
    return Math.max(240, layerW - (hidden ? 64 : 48 + 332 + 16));
  };

  if (!displayed) return null;
  return (
    <div
      ref={layerRef}
      className={`diff-layer js-motion from-${origin} ${target ? 'is-open' : 'is-closing'}`}
      inert={!target}
    >
      <button
        ref={backdropRef}
        className="diff-backdrop"
        aria-label={t('rail.closeDiffBackdrop')}
        onClick={close}
        tabIndex={-1}
      />
      <div
        ref={floatRef}
        className="diff-float"
        style={{ '--diff-ratio': String(ratio) } as React.CSSProperties}
      >
        <Preview target={displayed} close={close} open={open} />
        <div
          className="diff-resizer"
          role="separator"
          aria-label={t('rail.diffResizerLabel')}
          aria-orientation="vertical"
          aria-valuemin={20}
          aria-valuemax={100}
          aria-valuenow={Math.round(ratio * 100)}
          tabIndex={0}
          onDoubleClick={() => setRatio(1)}
          onKeyDown={(event) => {
            if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
              event.preventDefault();
              const availablePx = measureAvailableWidth();
              setRatio((value) =>
                stepDiffDrawerRatio({
                  ratio: value,
                  availablePx,
                  origin,
                  key: event.key as 'ArrowLeft' | 'ArrowRight',
                }),
              );
            } else if (event.key === 'Home' || event.key === 'Enter') {
              event.preventDefault();
              setRatio(1);
            }
          }}
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            const handle = event.currentTarget;
            const panel = floatRef.current;
            if (!panel) return;
            activeDragCleanupRef.current?.();
            const start = event.clientX;
            const initial = panel.getBoundingClientRect().width;
            const availablePx = measureAvailableWidth();
            const dir = origin === 'left' ? 1 : -1;
            let currentRatio = clampDiffDrawerRatio({ desiredPx: initial, availablePx }).ratio;
            let rafId = 0;
            let finished = false;
            const dragLock = beginResizeDrag('col');
            handle.classList.add('dragging');
            panel.classList.add('is-resizing');
            if (typeof handle.setPointerCapture === 'function') {
              handle.setPointerCapture(event.pointerId);
            }
            const applyRatio = () => {
              rafId = 0;
              panel.style.setProperty('--diff-ratio', String(currentRatio));
            };
            const move = (e: PointerEvent) => {
              e.preventDefault();
              const res = clampDiffDrawerRatio({
                desiredPx: initial + (e.clientX - start) * dir,
                availablePx,
              });
              currentRatio = res.ratio;
              if (res.boundary === 'min') {
                dragLock.setCursor(origin === 'left' ? 'col-e' : 'col-w');
              } else if (res.boundary === 'max') {
                dragLock.setCursor(origin === 'left' ? 'col-w' : 'col-e');
              } else {
                dragLock.setCursor('col');
              }
              if (!rafId) {
                rafId = window.requestAnimationFrame(applyRatio);
              }
            };
            const end = () => {
              if (finished) return;
              finished = true;
              if (rafId) {
                window.cancelAnimationFrame(rafId);
                rafId = 0;
              }
              panel.style.setProperty('--diff-ratio', String(currentRatio));
              dragLock.end();
              handle.classList.remove('dragging');
              panel.classList.remove('is-resizing');
              handle.removeEventListener('pointermove', move);
              handle.removeEventListener('pointerup', end);
              handle.removeEventListener('pointercancel', end);
              handle.removeEventListener('lostpointercapture', end);
              if (activeDragCleanupRef.current === end) {
                activeDragCleanupRef.current = null;
              }
              setRatio(currentRatio);
            };
            activeDragCleanupRef.current = end;
            handle.addEventListener('pointermove', move);
            handle.addEventListener('pointerup', end);
            handle.addEventListener('pointercancel', end);
            handle.addEventListener('lostpointercapture', end);
          }}
        />
      </div>
    </div>
  );
}
