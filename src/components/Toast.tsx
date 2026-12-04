import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, CheckCircle2, Info, X, XCircle } from 'lucide-react';
import {
  MOTION_EASE,
  REDUCED_FADE_MS,
  cancelAnimations,
  finishAnimations,
  prefersReducedMotion,
  safeAnimate,
} from '../motion';
import { useApp } from '../state';
import type { Toast, ToastKind } from '../toast';

const ICONS: Record<ToastKind, typeof Info> = {
  success: CheckCircle2,
  error: XCircle,
  warning: AlertTriangle,
  info: Info,
};

/**
 * 右下角通知栈：成功 / 失败 / 警告 / 信息统一从这里出。
 * 用 popover 进入 top layer，保证设置这类原生 dialog 打开时也能浮在上面。
 * 悬浮或聚焦时暂停自动消失，离场播放向右淡退并对剩余兄弟项做 FLIP 平滑补位。
 */
function ToastItem({
  toast,
  exiting,
  dismiss,
}: {
  toast: Toast;
  exiting: boolean;
  dismiss: (id: string) => void;
}) {
  const { t } = useTranslation('common');
  const [paused, setPaused] = useState(false);
  const action = toast.action;
  useEffect(() => {
    if (!toast.ttl || paused || exiting) return;
    const timer = window.setTimeout(() => dismiss(toast.id), toast.ttl);
    return () => window.clearTimeout(timer);
  }, [toast.id, toast.ttl, toast.createdAt, paused, exiting, dismiss]);

  const Icon = ICONS[toast.kind];
  const compact = !toast.title && !action && !toast.message.includes('\n') && toast.message.length <= 36;
  const sticky = toast.ttl === 0;

  return (
    <div
      data-toast-id={toast.id}
      className={`toast js-motion toast-${toast.kind} ${compact ? 'is-compact' : 'is-rich'} ${sticky ? 'is-sticky' : ''} ${paused ? 'is-paused' : ''}`}
      role={toast.kind === 'error' ? 'alert' : 'status'}
      inert={exiting}
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onFocusCapture={() => setPaused(true)}
      onBlurCapture={() => setPaused(false)}
    >
      <span className="toast-icon" aria-hidden="true">
        <Icon size={15} strokeWidth={2.1} />
      </span>
      <div className="toast-content">
        {toast.title && <strong className="toast-title">{toast.title}</strong>}
        <span className={`toast-message ${toast.title ? '' : 'solo'}`}>{toast.message}</span>
        {action && (
          <div className="toast-actions">
            <button
              className="toast-action"
              onClick={() => {
                dismiss(toast.id);
                action.run();
              }}
            >
              {action.label}
            </button>
          </div>
        )}
      </div>
      {toast.count > 1 && (
        <span className="toast-count" title={t('toast.repeated', { count: toast.count })}>
          ×{toast.count}
        </span>
      )}
      <button className="toast-close" aria-label={t('toast.close')} onClick={() => dismiss(toast.id)}>
        <X size={13} />
      </button>
      {toast.ttl > 0 && (
        <span
          key={toast.createdAt}
          className="toast-progress"
          style={{ '--toast-ttl': `${toast.ttl}ms` } as React.CSSProperties}
          aria-hidden="true"
        />
      )}
    </div>
  );
}

export function ToastStack() {
  const { t } = useTranslation('common');
  const toasts = useApp((s) => s.toasts);
  const dismiss = useApp((s) => s.dismissToast);
  const ref = useRef<HTMLDivElement>(null);

  const [rendered, setRendered] = useState<Toast[]>(toasts);
  const [exitingIds, setExitingIds] = useState<Set<string>>(() => new Set());
  const prevTopMapRef = useRef<Map<string, number>>(new Map());
  const enteredIdsRef = useRef<Set<string>>(new Set());
  const exitStartedRef = useRef<Set<string>>(new Set());
  const exitAnimsRef = useRef<Map<string, Animation>>(new Map());

  useEffect(() => {
    const liveIds = new Set(toasts.map((item) => item.id));
    setRendered((prev) => {
      const next: Toast[] = [];
      const seen = new Set<string>();
      for (const item of prev) {
        const fresh = toasts.find((x) => x.id === item.id);
        if (fresh) {
          next.push(fresh);
          seen.add(fresh.id);
        } else {
          // 暂留正在播退场动画的旧通知
          next.push(item);
          seen.add(item.id);
        }
      }
      for (const item of toasts) {
        if (!seen.has(item.id)) next.push(item);
      }
      return next;
    });
    setExitingIds((prev) => {
      const next = new Set(prev);
      for (const id of liveIds) {
        next.delete(id);
        const anim = exitAnimsRef.current.get(id);
        if (anim) {
          cancelAnimations([anim]);
          exitAnimsRef.current.delete(id);
          exitStartedRef.current.delete(id);
        }
      }
      return next;
    });
  }, [toasts]);

  // 对比 live toasts，把已从 store 移除的项标为退场中
  useEffect(() => {
    const liveIds = new Set(toasts.map((item) => item.id));
    setExitingIds((prev) => {
      let changed = false;
      const next = new Set(prev);
      for (const item of rendered) {
        if (!liveIds.has(item.id) && !next.has(item.id)) {
          next.add(item.id);
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [toasts, rendered]);

  useEffect(() => {
    const node = ref.current;
    if (!node || typeof node.showPopover !== 'function') return;
    try {
      if (rendered.length && !node.matches(':popover-open')) node.showPopover();
      else if (!rendered.length && node.matches(':popover-open')) node.hidePopover();
    } catch {
      /* 不支持时退化成普通 fixed 定位 */
    }
  }, [rendered.length]);

  // 新增入场 + 退场动画 + 剩余兄弟项 FLIP 补位
  useLayoutEffect(() => {
    const stack = ref.current;
    if (!stack) return;
    const reduced = prefersReducedMotion();
    const els = [...stack.querySelectorAll<HTMLElement>('[data-toast-id]')];
    const nextTopMap = new Map<string, number>();

    for (const el of els) {
      const id = el.dataset.toastId!;
      const isExiting = exitingIds.has(id);
      if (!isExiting) {
        if (enteredIdsRef.current.has(id) && typeof el.getAnimations === 'function') {
          cancelAnimations(el.getAnimations());
        }
        const curTop = el.getBoundingClientRect().top;
        nextTopMap.set(id, curTop);
        if (!enteredIdsRef.current.has(id)) {
          enteredIdsRef.current.add(id);
          safeAnimate(
            el,
            reduced
              ? [{ opacity: 0 }, { opacity: 1 }]
              : [
                  { opacity: 0, transform: 'translate3d(0, 12px, 0) scale(0.95)' },
                  { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
                ],
            { duration: reduced ? REDUCED_FADE_MS : 250, easing: MOTION_EASE },
          );
        } else {
          const prevTop = prevTopMapRef.current.get(id);
          if (!reduced && prevTop !== undefined) {
            const dy = prevTop - curTop;
            if (Math.abs(dy) >= 0.5) {
              safeAnimate(
                el,
                [
                  { transform: `translate3d(0, ${dy.toFixed(1)}px, 0)` },
                  { transform: 'translate3d(0, 0, 0)' },
                ],
                { duration: 240, easing: MOTION_EASE },
              );
            }
          }
        }
      } else if (!exitStartedRef.current.has(id)) {
        exitStartedRef.current.add(id);
        const anim = safeAnimate(
          el,
          reduced
            ? [{ opacity: 1 }, { opacity: 0 }]
            : [
                { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
                { opacity: 0, transform: 'translate3d(20px, 0, 0) scale(0.96)' },
              ],
          { duration: reduced ? REDUCED_FADE_MS : 190, easing: MOTION_EASE, fill: 'forwards' },
        );
        if (anim) exitAnimsRef.current.set(id, anim);
        const removeExited = () => {
          exitAnimsRef.current.delete(id);
          exitStartedRef.current.delete(id);
          enteredIdsRef.current.delete(id);
          // 在卸载前快照剩余兄弟项当前位置，供下一帧 FLIP 补位
          const liveStack = ref.current;
          if (liveStack) {
            const snap = new Map<string, number>();
            liveStack.querySelectorAll<HTMLElement>('[data-toast-id]').forEach((node) => {
              const nid = node.dataset.toastId;
              if (nid && nid !== id) snap.set(nid, node.getBoundingClientRect().top);
            });
            prevTopMapRef.current = snap;
          }
          setRendered((prev) => prev.filter((item) => item.id !== id));
          setExitingIds((prev) => {
            if (!prev.has(id)) return prev;
            const next = new Set(prev);
            next.delete(id);
            return next;
          });
        };
        if (!anim) removeExited();
        else void finishAnimations([anim]).then(removeExited);
      }
    }

    prevTopMapRef.current = nextTopMap;
  }, [rendered, exitingIds]);

  return (
    <div ref={ref} popover="manual" className="toast-stack" role="region" aria-label={t('toast.regionLabel')}>
      {rendered.map((toast) => (
        <ToastItem key={toast.id} toast={toast} exiting={exitingIds.has(toast.id)} dismiss={dismiss} />
      ))}
    </div>
  );
}
