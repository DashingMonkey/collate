import { useEffect, useLayoutEffect, useRef, type ReactNode } from 'react';
import {
  animateCollapsible,
  cancelAnimations,
  detectCollapsibleGapCompensation,
  finishAnimations,
  prefersReducedMotion,
  usePresence,
  wasRecentKeyboardInput,
  type CollapsibleGapCompensation,
} from '../motion';

export interface CollapsibleProps {
  open: boolean;
  id?: string;
  className?: string;
  openDuration?: number;
  closeDuration?: number;
  onExited?: () => void;
  children: ReactNode;
}

/**
 * 轻量通用折叠展开容器：
 * - 关闭静默时不驻留 DOM，杜绝隐藏态下的焦点陷阱与父级 Flex/Grid 幽灵间距；
 * - 展开/收起支持中途打断无缝折返，自动补偿父级 `row-gap`，并统一响应 `prefers-reduced-motion`；
 * - 静止展开态保持 `overflow: visible` 与 `height: auto`，不裁切内部控件焦点光晕，动态增减子内容时自然伸缩。
 */
export function Collapsible({
  open,
  id,
  className,
  openDuration = 200,
  closeDuration = 175,
  onExited,
  children,
}: CollapsibleProps) {
  const presence = usePresence(open, closeDuration + 120);
  const outerRef = useRef<HTMLDivElement>(null);
  const innerRef = useRef<HTMLDivElement>(null);
  const animsRef = useRef<Animation[]>([]);
  const prevOpenRef = useRef<boolean>(open);
  const pendingExitNotifyRef = useRef(false);
  const activeGapRef = useRef<CollapsibleGapCompensation | null>(null);
  const genRef = useRef(0);
  const onExitedRef = useRef(onExited);
  onExitedRef.current = onExited;

  useEffect(() => {
    return () => {
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
    };
  }, []);

  useLayoutEffect(() => {
    if (!presence.mounted) {
      cancelAnimations(animsRef.current);
      animsRef.current = [];
      prevOpenRef.current = open;
      activeGapRef.current = null;
      if (pendingExitNotifyRef.current) {
        pendingExitNotifyRef.current = false;
        onExitedRef.current?.();
      }
      return;
    }

    const outer = outerRef.current;
    const inner = innerRef.current;
    if (!outer || !inner) {
      prevOpenRef.current = open;
      return;
    }

    const wasOpen = prevOpenRef.current;
    prevOpenRef.current = open;

    // 首次即以展开态挂载时直接静止就位，不播冗余展开动画
    if (wasOpen === open) {
      if (open) {
        outer.style.overflow = '';
      }
      return;
    }

    pendingExitNotifyRef.current = !open;

    const myGen = ++genRef.current;
    const hadRunningAnim = animsRef.current.some((a) => a.playState === 'running');
    const gap =
      hadRunningAnim && activeGapRef.current ? activeGapRef.current : detectCollapsibleGapCompensation(outer);
    activeGapRef.current = gap;

    let fromHeight: number | null = null;
    let fromMargin: number | null = null;
    let fromOpacity: number | null = null;
    if (hadRunningAnim && typeof window !== 'undefined' && typeof window.getComputedStyle === 'function') {
      const outerCs = window.getComputedStyle(outer);
      const innerCs = window.getComputedStyle(inner);
      const liveH = Number.parseFloat(outerCs.height);
      const liveOp = Number.parseFloat(innerCs.opacity);
      if (Number.isFinite(liveH)) fromHeight = liveH;
      if (Number.isFinite(liveOp)) fromOpacity = liveOp;
      if (gap) {
        const liveM = Number.parseFloat(outerCs[gap.prop]);
        if (Number.isFinite(liveM)) fromMargin = liveM;
      }
    }

    cancelAnimations(animsRef.current);
    animsRef.current = [];

    if (!prefersReducedMotion()) {
      outer.style.overflow = 'hidden';
    }
    const anims = animateCollapsible(outer, inner, open, {
      duration: open ? openDuration : closeDuration,
      viaKeyboard: wasRecentKeyboardInput(),
      gap,
      fromHeight,
      fromMargin,
      fromOpacity,
    });
    animsRef.current = anims;

    if (open) {
      if (anims.length === 0) {
        outer.style.overflow = '';
        activeGapRef.current = null;
        return;
      }
      void finishAnimations(anims).then(() => {
        if (genRef.current !== myGen) return;
        outer.style.overflow = '';
        activeGapRef.current = null;
        animsRef.current = [];
      });
    } else {
      if (anims.length === 0) {
        activeGapRef.current = null;
        presence.finishExit();
        return;
      }
      void finishAnimations(anims).then(() => {
        if (genRef.current !== myGen) return;
        activeGapRef.current = null;
        presence.finishExit();
      });
    }
  }, [open, presence.mounted, presence.finishExit, openDuration, closeDuration]);

  if (!presence.mounted) return null;

  return (
    <div
      ref={outerRef}
      id={id}
      className={className ? `collapsible ${className}` : 'collapsible'}
      inert={!open}
    >
      <div ref={innerRef} className="collapsible-inner">
        {children}
      </div>
    </div>
  );
}
