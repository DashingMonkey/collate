import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { PreviewTarget } from '../../shared/types';
import {
  MOTION_EASE,
  REDUCED_FADE_MS,
  cancelAnimations,
  finishAnimations,
  isKeyboardModality,
  prefersReducedMotion,
  safeAnimate,
} from '../motion';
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
  const [width, setWidth] = useState(960);
  const layerRef = useRef<HTMLDivElement>(null);
  const backdropRef = useRef<HTMLButtonElement>(null);
  const floatRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const openedByKeyboardRef = useRef(false);
  const wasOpenRef = useRef(Boolean(target));
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);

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

  // 仅在组件真正卸载时取消在途动画，不在上方 useLayoutEffect 的 cleanup 里取消，以保持开合中途打断的实时位置读取。
  useEffect(() => {
    return () => {
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
    };
  }, []);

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
        style={{ '--diff-width': `${width}px` } as React.CSSProperties}
      >
        <Preview target={displayed} close={close} open={open} />
        <div
          className="diff-resizer"
          role="separator"
          aria-label={t('rail.diffResizerLabel')}
          aria-orientation="vertical"
          aria-valuenow={width}
          tabIndex={0}
          onKeyDown={(event) => {
            if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
              event.preventDefault();
              setWidth((value) =>
                Math.max(420, Math.min(1600, value + (event.key === 'ArrowRight' ? 20 : -20))),
              );
            }
          }}
          onPointerDown={(event) => {
            const handle = event.currentTarget;
            const start = event.clientX;
            const initial = handle.parentElement!.getBoundingClientRect().width;
            handle.classList.add('dragging');
            handle.setPointerCapture(event.pointerId);
            const move = (e: PointerEvent) =>
              setWidth(
                Math.max(420, Math.min(1600, initial + (e.clientX - start) * (origin === 'left' ? 1 : -1))),
              );
            const end = () => {
              handle.classList.remove('dragging');
              handle.removeEventListener('pointermove', move);
              handle.removeEventListener('pointerup', end);
              handle.removeEventListener('pointercancel', end);
              handle.removeEventListener('lostpointercapture', end);
            };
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
