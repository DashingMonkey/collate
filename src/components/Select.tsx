import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Check, ChevronDown } from 'lucide-react';
import {
  animatePopoverEnter,
  animatePopoverExit,
  cancelAnimations,
  computeFloatingMenuLayout,
  finishAnimations,
  registerPortalOwner,
  scrollChildIntoView,
  usePresence,
  type FloatingMenuLayout,
} from '../motion';
import { ScrollArea } from './ScrollArea';

export type SelectOption = { value: string; label: string; description?: string };

export function Select({
  value,
  onChange,
  options,
  variant = '',
  className = '',
  ariaLabel,
  title,
  placeholder,
  disabled,
}: {
  value: string;
  onChange: (value: string) => void;
  options: SelectOption[];
  variant?: 'ghost' | 'scope' | 'block' | 'mini' | '';
  className?: string;
  ariaLabel?: string;
  title?: string;
  placeholder?: string;
  disabled?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const [layout, setLayout] = useState<FloatingMenuLayout | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const hoverPillRef = useRef<HTMLSpanElement>(null);
  const viaKeyboardRef = useRef(false);
  const layoutRef = useRef<FloatingMenuLayout | null>(null);
  const syncLayoutRef = useRef<() => FloatingMenuLayout | null>(() => null);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);
  const { mounted, finishExit } = usePresence(open, 240);
  const selected = options.find((o) => o.value === value);
  const label = selected?.label ?? placeholder ?? '';

  const closeMenu = useCallback((returnFocus = false, viaKeyboard = false) => {
    viaKeyboardRef.current = viaKeyboard;
    setOpen(false);
    if (returnFocus) {
      window.requestAnimationFrame(() => triggerRef.current?.focus({ preventScroll: true }));
    }
  }, []);

  const syncLayout = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return null;
    const triggerRect = trigger.getBoundingClientRect();
    const menu = menuRef.current;
    const list = listRef.current;
    const measured = menu
      ? {
          width: menu.offsetWidth || menu.scrollWidth,
          height: (list ? list.scrollHeight : menu.scrollHeight) + 2,
        }
      : { width: triggerRect.width, height: Math.min(280, options.length * 34 + 10) };
    const next = computeFloatingMenuLayout(
      triggerRect,
      { width: window.innerWidth, height: window.innerHeight },
      measured,
      {
        align: variant === 'scope' ? 'right' : 'left',
        matchTriggerWidth: variant === 'block',
        minWidth: variant === 'scope' ? 180 : variant === 'ghost' ? 240 : triggerRect.width,
        maxWidth: variant === 'ghost' ? 360 : 340,
      },
    );
    layoutRef.current = next;
    setLayout((prev) =>
      prev &&
      prev.left === next.left &&
      prev.top === next.top &&
      prev.bottom === next.bottom &&
      prev.width === next.width &&
      prev.minWidth === next.minWidth &&
      prev.maxWidth === next.maxWidth &&
      prev.maxHeight === next.maxHeight &&
      prev.transformOrigin === next.transformOrigin
        ? prev
        : next,
    );
    return next;
  }, [variant, options.length]);
  syncLayoutRef.current = syncLayout;

  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      const target = e.target as Node;
      if (rootRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      closeMenu(false, false);
    };
    const onReposition = (e: Event) => {
      if (e.type === 'scroll' && menuRef.current?.contains(e.target as Node)) return;
      syncLayout();
    };
    document.addEventListener('mousedown', onDoc);
    window.addEventListener('resize', onReposition);
    window.addEventListener('scroll', onReposition, true);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      window.removeEventListener('resize', onReposition);
      window.removeEventListener('scroll', onReposition, true);
    };
  }, [open, closeMenu, syncLayout]);

  useLayoutEffect(() => {
    if (!mounted) return;
    const menu = menuRef.current;
    if (!menu) return;
    registerPortalOwner(menu, rootRef.current);

    if (open && typeof menu.showPopover === 'function') {
      try {
        if (!menu.matches(':popover-open')) menu.showPopover();
      } catch {
        /* 退化为普通 fixed 定位 */
      }
    }

    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);

    if (open) {
      const pos = syncLayoutRef.current();
      const originX = pos?.alignRight ? 4 : -4;
      const originY = pos?.placement === 'top' ? 6 : -6;
      animsRef.current = animatePopoverEnter(menu, {
        viaKeyboard: viaKeyboardRef.current,
        originX,
        originY,
        itemSelector: '.xselect-item',
      });
    } else {
      const pos = layoutRef.current;
      const originX = pos?.alignRight ? 4 : -4;
      const originY = pos?.placement === 'top' ? 5 : -5;
      const anims = animatePopoverExit(menu, {
        viaKeyboard: viaKeyboardRef.current,
        originX,
        originY,
      });
      animsRef.current = anims;
      const cleanup = () => {
        if (genRef.current !== myGen) return;
        if (typeof menu.hidePopover === 'function') {
          try {
            if (menu.matches(':popover-open')) menu.hidePopover();
          } catch {
            /* 忽略已关闭状态 */
          }
        }
        finishExit();
      };
      if (anims.length === 0) cleanup();
      else void finishAnimations(anims).then(cleanup);
    }

    return () => {
      if (!open) cancelAnimations(animsRef.current);
      registerPortalOwner(menu, null);
    };
  }, [open, mounted, finishExit]);

  const syncHoverPill = useCallback((idx: number) => {
    const list = listRef.current;
    const pill = hoverPillRef.current;
    if (!list || !pill) return;
    const item = list.querySelectorAll<HTMLElement>('.xselect-item')[idx];
    if (!item || item.classList.contains('selected')) {
      pill.style.opacity = '0';
      return;
    }
    pill.style.opacity = '1';
    pill.style.height = `${item.offsetHeight}px`;
    pill.style.transform = `translate3d(0, ${item.offsetTop}px, 0)`;
  }, []);

  useEffect(() => {
    if (!open) return;
    const list = listRef.current;
    const item = list?.querySelectorAll<HTMLElement>('.xselect-item')[active] ?? null;
    scrollChildIntoView(list, item);
    syncHoverPill(active);
  }, [open, active, syncHoverPill]);

  function openMenu(viaKeyboard: boolean) {
    if (disabled) return;
    viaKeyboardRef.current = viaKeyboard;
    setActive(
      Math.max(
        0,
        options.findIndex((o) => o.value === value),
      ),
    );
    syncLayout();
    setOpen(true);
  }

  function choose(v: string, viaKeyboard = false) {
    onChange(v);
    closeMenu(viaKeyboard, viaKeyboard);
  }

  function onKeyDown(e: React.KeyboardEvent) {
    if (disabled) return;
    if (!open) {
      if (['ArrowDown', 'ArrowUp', 'Enter', ' '].includes(e.key)) {
        e.preventDefault();
        openMenu(true);
      }
      return;
    }
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (options.length === 0) return;
      setActive((a) => (a + 1) % options.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (options.length === 0) return;
      setActive((a) => (a - 1 + options.length) % options.length);
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      if (options[active]) choose(options[active].value, true);
    } else if (e.key === 'Escape' || e.key === 'Tab') {
      if (e.key === 'Escape') {
        // 与 WAI-ARIA combobox 一致：Escape 只关闭下拉，不再触发外层 <dialog> 的 cancel。
        e.preventDefault();
        e.stopPropagation();
      }
      closeMenu(e.key === 'Escape', true);
    }
  }

  return (
    <div ref={rootRef} className={`xselect ${variant} ${open ? 'open' : ''} ${className}`} title={title}>
      <button
        ref={triggerRef}
        type="button"
        className="xselect-btn"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={ariaLabel}
        disabled={disabled}
        onClick={(e) => (open ? closeMenu(false, e.detail === 0) : openMenu(e.detail === 0))}
        onKeyDown={onKeyDown}
      >
        <span className="xselect-value">{label}</span>
        <ChevronDown size={13} className="xselect-chev" />
      </button>
      {mounted &&
        createPortal(
          <div
            ref={menuRef}
            popover="manual"
            className={`xselect-menu is-portaled js-motion ${variant}`}
            role="listbox"
            inert={!open}
            style={
              layout
                ? {
                    left: layout.left,
                    ...(layout.top !== undefined ? { top: layout.top } : {}),
                    ...(layout.bottom !== undefined ? { bottom: layout.bottom } : {}),
                    ...(layout.width !== undefined ? { width: layout.width } : {}),
                    minWidth: layout.minWidth,
                    maxWidth: layout.maxWidth,
                    maxHeight: layout.maxHeight,
                    transformOrigin: layout.transformOrigin,
                  }
                : undefined
            }
          >
            <ScrollArea
              layout="grow"
              viewportRef={listRef}
              viewportClassName="xselect-list has-hover-pill"
              viewportProps={{
                onMouseLeave: () => {
                  if (hoverPillRef.current) hoverPillRef.current.style.opacity = '0';
                },
              }}
            >
              <span ref={hoverPillRef} className="menu-hover-pill" aria-hidden="true" />
              {options.map((o, i) => (
                <button
                  type="button"
                  key={o.value}
                  role="option"
                  aria-selected={o.value === value}
                  className={`xselect-item ${o.value === value ? 'selected' : ''} ${i === active ? 'active' : ''}`}
                  onMouseEnter={() => {
                    setActive(i);
                    syncHoverPill(i);
                  }}
                  onClick={(e) => choose(o.value, e.detail === 0)}
                >
                  <span className="xitem-main">
                    {o.label}
                    {o.description && <small>{o.description}</small>}
                  </span>
                  <Check size={14} className="xcheck" />
                </button>
              ))}
            </ScrollArea>
          </div>,
          // 若位于原生 showModal() <dialog> 内，须挂到该 dialog 子树中（避免被模态对话框标为 inert 不可点击），
          // 同时配合 popover="manual" 升入 Top Layer，确保不被弹窗 overflow 裁切。
          rootRef.current?.closest('dialog') ?? document.body,
        )}
    </div>
  );
}
