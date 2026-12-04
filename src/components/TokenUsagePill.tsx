import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { Coins } from 'lucide-react';
import {
  animatePopoverEnter,
  animatePopoverExit,
  cancelAnimations,
  finishAnimations,
  usePresence,
} from '../motion';
import { formatTokenCompact, formatTokenExact, usageBarSegments, type NormalizedUsage } from '../usage';

export interface TokenUsagePillProps {
  usage: NormalizedUsage;
  toolCalls?: number;
  model?: string;
  prefix?: string;
  live?: boolean;
}

interface PopoverPos {
  left: number;
  top?: number;
  bottom?: number;
}

const POP_WIDTH = 252;
const ESTIMATED_HEIGHT = 204;

function computePosition(rect: DOMRect): PopoverPos {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const left = Math.max(8, Math.min(rect.left, vw - POP_WIDTH - 8));
  const preferAbove = rect.bottom + ESTIMATED_HEIGHT + 12 > vh && rect.top > ESTIMATED_HEIGHT + 16;
  if (preferAbove) {
    return { left, bottom: Math.max(8, vh - rect.top + 6) };
  }
  return { left, top: Math.max(8, rect.bottom + 6) };
}

/**
 * 审查 Token 用量胶囊 + 渐进披露明细浮层：
 * - 默认态仅显示紧凑总量（如 18.4k tokens），避免打断阅读；
 * - 悬停、点击或键盘聚焦时通过 Portal 弹出明细卡，展示输入/缓存/输出/推理构成与工具调用次数。
 */
export function TokenUsagePill({ usage, toolCalls, model, prefix, live = false }: TokenUsagePillProps) {
  const { t } = useTranslation('common');
  const popId = useId();
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const showTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [open, setOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [pos, setPos] = useState<PopoverPos>({ left: 8, top: 8 });
  const posBottomRef = useRef<number | undefined>(undefined);
  posBottomRef.current = pos.bottom;
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);
  const { mounted, finishExit } = usePresence(open, 220);

  const clearTimers = useCallback(() => {
    if (showTimerRef.current) {
      clearTimeout(showTimerRef.current);
      showTimerRef.current = null;
    }
    if (hideTimerRef.current) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  }, []);

  const syncPosition = useCallback(() => {
    const el = btnRef.current;
    if (!el) return;
    setPos(computePosition(el.getBoundingClientRect()));
  }, []);

  const closeAll = useCallback(() => {
    clearTimers();
    setPinned(false);
    setOpen(false);
  }, [clearTimers]);

  const scheduleShow = useCallback(() => {
    if (hideTimerRef.current) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
    if (open) {
      syncPosition();
      return;
    }
    if (showTimerRef.current) clearTimeout(showTimerRef.current);
    showTimerRef.current = setTimeout(() => {
      showTimerRef.current = null;
      syncPosition();
      setOpen(true);
    }, 80);
  }, [open, syncPosition]);

  const scheduleHide = useCallback(() => {
    if (pinned) return;
    if (showTimerRef.current) {
      clearTimeout(showTimerRef.current);
      showTimerRef.current = null;
    }
    if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
    hideTimerRef.current = setTimeout(() => {
      hideTimerRef.current = null;
      setOpen(false);
    }, 160);
  }, [pinned]);

  const cancelHide = useCallback(() => {
    if (hideTimerRef.current) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  }, []);

  useEffect(() => clearTimers, [clearTimers]);

  useLayoutEffect(() => {
    if (!mounted) return;
    const pop = popRef.current;
    if (!pop) return;
    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);
    const originY = posBottomRef.current !== undefined ? 5 : -5;
    if (open) {
      animsRef.current = animatePopoverEnter(pop, { originX: -3, originY, duration: 200 });
    } else {
      const anims = animatePopoverExit(pop, { originX: -3, originY, duration: 155 });
      animsRef.current = anims;
      if (anims.length === 0) {
        finishExit();
      } else {
        void finishAnimations(anims).then(() => {
          if (genRef.current === myGen) finishExit();
        });
      }
    }
    return () => {
      if (!open) cancelAnimations(animsRef.current);
    };
  }, [open, mounted, finishExit]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node;
      if (btnRef.current?.contains(target) || popRef.current?.contains(target)) return;
      closeAll();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.stopPropagation();
        closeAll();
        btnRef.current?.focus();
      }
    };
    const onScrollOrResize = () => closeAll();
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('scroll', onScrollOrResize, true);
    window.addEventListener('resize', onScrollOrResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('scroll', onScrollOrResize, true);
      window.removeEventListener('resize', onScrollOrResize);
    };
  }, [open, closeAll]);

  const segments = usageBarSegments(usage);
  const hasSplit = usage.inputTokens > 0 || usage.outputTokens > 0;
  const cachePct =
    usage.cachedInputTokens && usage.inputTokens > 0
      ? Math.round((usage.cachedInputTokens / usage.inputTokens) * 100)
      : 0;
  const hasFooter = Boolean(live || (toolCalls && toolCalls > 0) || model);
  const compactLabel = `${prefix ? `${prefix} ` : ''}${formatTokenCompact(usage.totalTokens)} tokens`;

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={`pill mono usage-pill${open ? ' open' : ''}${live ? ' is-live' : ''}`}
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        aria-label={t(live ? 'usage.liveAria' : 'usage.reviewAria', {
          total: formatTokenExact(usage.totalTokens),
        })}
        onMouseEnter={scheduleShow}
        onMouseLeave={scheduleHide}
        onFocus={() => {
          clearTimers();
          syncPosition();
          setOpen(true);
        }}
        onBlur={(event) => {
          const next = event.relatedTarget as Node | null;
          if (!pinned && (!next || !popRef.current?.contains(next))) {
            setOpen(false);
          }
        }}
        onClick={(event) => {
          event.stopPropagation();
          clearTimers();
          if (pinned) {
            setPinned(false);
            setOpen(false);
          } else {
            syncPosition();
            setPinned(true);
            setOpen(true);
          }
        }}
      >
        <Coins size={11} aria-hidden="true" />
        <span>{compactLabel}</span>
      </button>
      {mounted &&
        createPortal(
          <div
            ref={popRef}
            id={popId}
            role="tooltip"
            className="usage-pop js-motion"
            inert={!open}
            data-placement={pos.bottom !== undefined ? 'top' : 'bottom'}
            style={{
              left: pos.left,
              width: POP_WIDTH,
              ...(pos.top !== undefined ? { top: pos.top } : {}),
              ...(pos.bottom !== undefined ? { bottom: pos.bottom } : {}),
            }}
            onMouseEnter={cancelHide}
            onMouseLeave={scheduleHide}
            onClick={(event) => event.stopPropagation()}
          >
            <div className="usage-pop-head">
              <span>{t(live ? 'usage.liveTotal' : 'usage.reviewTotal')}</span>
              <strong className="mono usage-pop-total">{formatTokenExact(usage.totalTokens)}</strong>
            </div>
            <div className="usage-pop-body">
              {segments && (
                <div className="usage-bar" aria-hidden="true">
                  {segments.uncachedInputPct > 0 && (
                    <span
                      className="usage-bar-seg input"
                      style={{ width: `${segments.uncachedInputPct}%` }}
                    />
                  )}
                  {segments.cachedInputPct > 0 && (
                    <span className="usage-bar-seg cached" style={{ width: `${segments.cachedInputPct}%` }} />
                  )}
                  {segments.outputPct > 0 && (
                    <span className="usage-bar-seg output" style={{ width: `${segments.outputPct}%` }} />
                  )}
                </div>
              )}
              {hasSplit ? (
                <div className="usage-rows">
                  <div className="usage-row">
                    <span className="usage-label">
                      <span className="usage-dot input" aria-hidden="true" />
                      {t('usage.input')}
                    </span>
                    <span className="mono usage-val">{formatTokenExact(usage.inputTokens)}</span>
                  </div>
                  {usage.cachedInputTokens !== undefined && usage.cachedInputTokens > 0 && (
                    <div className="usage-row sub">
                      <span className="usage-label">
                        <span className="usage-dot cached" aria-hidden="true" />
                        {t('usage.cachedHit')}
                      </span>
                      <span className="mono usage-val">
                        {cachePct > 0 ? `${cachePct}% · ` : ''}
                        {formatTokenExact(usage.cachedInputTokens)}
                      </span>
                    </div>
                  )}
                  <div className="usage-row">
                    <span className="usage-label">
                      <span className="usage-dot output" aria-hidden="true" />
                      {t('usage.output')}
                    </span>
                    <span className="mono usage-val">{formatTokenExact(usage.outputTokens)}</span>
                  </div>
                  {usage.reasoningTokens !== undefined && usage.reasoningTokens > 0 && (
                    <div className="usage-row sub">
                      <span className="usage-label">{t('usage.reasoning')}</span>
                      <span className="mono usage-val">{formatTokenExact(usage.reasoningTokens)}</span>
                    </div>
                  )}
                </div>
              ) : (
                <p className="usage-pop-note">{t('usage.noSplit')}</p>
              )}
            </div>
            {hasFooter && (
              <div className="usage-pop-foot">
                {toolCalls !== undefined && toolCalls > 0 && (
                  <div className="usage-row meta">
                    <span className="usage-label">{t('usage.toolCalls')}</span>
                    <span className="mono usage-val">{t('counts.toolCalls', { count: toolCalls })}</span>
                  </div>
                )}
                {model && (
                  <div className="usage-row meta">
                    <span className="usage-label">{t('usage.model')}</span>
                    <span className="mono usage-val usage-pop-model" title={model}>
                      {model}
                    </span>
                  </div>
                )}
                {live && <div className="usage-pop-live-note">{t('usage.liveNote')}</div>}
              </div>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
