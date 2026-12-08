import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, FolderGit2, FolderOpen, FolderPlus, Search, X } from 'lucide-react';
import type { Workspace } from '../../shared/types';
import {
  animatePopoverEnter,
  animatePopoverExit,
  cancelAnimations,
  finishAnimations,
  usePresence,
} from '../motion';
import { fullPath } from '../workbench';
import { ScrollArea } from './ScrollArea';

export function WorkspaceSwitcher({
  workspaces,
  activeId,
  openedWorkspaces,
  windowLabel,
  platform,
  onSelect,
  onAdd,
  onForget,
  onReveal,
}: {
  workspaces: Workspace[];
  activeId: string;
  openedWorkspaces?: Record<string, string>;
  windowLabel?: string;
  platform: string;
  onSelect: (id: string) => void;
  onAdd: () => void;
  onForget: (id: string) => void;
  onReveal: (id: string) => void;
}) {
  const { t } = useTranslation('workbench');
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState('');
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const hoverPillRef = useRef<HTMLSpanElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const viaKeyboardRef = useRef(false);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);
  const { mounted, finishExit } = usePresence(open, 240);

  const visible = useMemo(() => workspaces.filter((w) => !w.forgotten), [workspaces]);
  const active = visible.find((w) => w.id === activeId) ?? workspaces.find((w) => w.id === activeId);
  const normalized = filter.trim().toLowerCase();
  const filtered = useMemo(
    () =>
      normalized
        ? visible.filter(
            (w) =>
              w.displayName.toLowerCase().includes(normalized) ||
              fullPath(w.rootDisplayPath, platform).toLowerCase().includes(normalized),
          )
        : visible,
    [visible, normalized, platform],
  );

  const closeMenu = useCallback((returnFocus = false, viaKeyboard = false) => {
    viaKeyboardRef.current = viaKeyboard;
    setOpen(false);
    if (returnFocus) {
      window.requestAnimationFrame(() => triggerRef.current?.focus({ preventScroll: true }));
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) closeMenu(false, false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        closeMenu(true, true);
      }
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open, closeMenu]);

  useLayoutEffect(() => {
    if (!mounted) return;
    const menu = menuRef.current;
    if (!menu) return;
    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);

    if (open) {
      animsRef.current = animatePopoverEnter(menu, {
        viaKeyboard: viaKeyboardRef.current,
        originX: -4,
        originY: -6,
        itemSelector: '.ws-row, .ws-add-btn',
      });
    } else {
      const anims = animatePopoverExit(menu, {
        viaKeyboard: viaKeyboardRef.current,
        originX: -4,
        originY: -6,
      });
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
    if (open && visible.length >= 6) {
      requestAnimationFrame(() => inputRef.current?.focus());
    } else if (!mounted && filter) {
      setFilter('');
    }
  }, [open, mounted, visible.length, filter]);

  const moveHoverPill = (row: HTMLElement) => {
    const pill = hoverPillRef.current;
    if (!pill) return;
    if (row.classList.contains('selected')) {
      pill.style.opacity = '0';
      return;
    }
    pill.style.opacity = '1';
    pill.style.height = `${row.offsetHeight}px`;
    pill.style.transform = `translate3d(0, ${row.offsetTop}px, 0)`;
  };
  const hideHoverPill = () => {
    if (hoverPillRef.current) hoverPillRef.current.style.opacity = '0';
  };

  return (
    <div ref={rootRef} className={`xselect ghost workspace-switcher ${open ? 'open' : ''}`}>
      <button
        ref={triggerRef}
        type="button"
        className="xselect-btn"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={t('workspace.label')}
        onClick={(e) => {
          viaKeyboardRef.current = e.detail === 0;
          setOpen((v) => !v);
        }}
      >
        <FolderGit2 size={14} className="ws-trigger-ic" />
        <span className="xselect-value">{active?.displayName ?? t('workspace.unopened')}</span>
        <ChevronDown size={13} className="xselect-chev" />
      </button>
      {mounted && (
        <div
          ref={menuRef}
          className="xselect-menu ws-menu js-motion"
          role="listbox"
          aria-label={t('workspace.listLabel')}
          inert={!open}
        >
          {visible.length >= 6 && (
            <div className="ws-search">
              <Search size={12} />
              <input
                ref={inputRef}
                value={filter}
                placeholder={t('workspace.filterPlaceholder')}
                onChange={(e) => setFilter(e.target.value)}
              />
            </div>
          )}
          <ScrollArea
            layout="grow"
            viewportRef={listRef}
            viewportClassName="ws-list has-hover-pill"
            viewportProps={{ onMouseLeave: hideHoverPill }}
          >
            <span ref={hoverPillRef} className="menu-hover-pill" aria-hidden="true" />
            {filtered.length === 0 && (
              <div className="ws-empty">
                {visible.length === 0 ? t('workspace.empty') : t('workspace.noMatch')}
              </div>
            )}
            {filtered.map((w) => {
              const selected = w.id === activeId;
              const openedOwner = openedWorkspaces?.[w.id];
              const openedElsewhere = Boolean(openedOwner && openedOwner !== windowLabel);
              const displayPath = fullPath(w.rootDisplayPath, platform);
              return (
                <div
                  key={w.id}
                  className={`ws-row ${selected ? 'selected' : ''}`}
                  onMouseEnter={(e) => moveHoverPill(e.currentTarget)}
                  onFocus={(e) => moveHoverPill(e.currentTarget)}
                >
                  <button
                    type="button"
                    role="option"
                    aria-selected={selected}
                    className={`xselect-item ws-pick ${selected ? 'selected' : ''}`}
                    title={openedElsewhere ? t('workspace.openedInOtherWindowTitle') : displayPath}
                    onClick={(e) => {
                      const viaKbd = e.detail === 0;
                      closeMenu(viaKbd, viaKbd);
                      if (w.id !== activeId) onSelect(w.id);
                    }}
                  >
                    <span className="ws-pick-body">
                      <span className="ws-pick-head">
                        <span className="ws-pick-name">{w.displayName}</span>
                        {openedElsewhere && (
                          <span className="ws-opened-badge">{t('workspace.openedInOtherWindow')}</span>
                        )}
                      </span>
                      <span className="ws-pick-path mono">{displayPath}</span>
                    </span>
                    <Check size={14} className="xcheck" />
                  </button>
                  <div className="ws-row-acts">
                    <button
                      type="button"
                      className="icon-btn xs"
                      title={platform === 'darwin' ? t('workspace.revealMac') : t('workspace.revealOther')}
                      aria-label={t('workspace.revealAria', { name: w.displayName })}
                      onClick={(e) => {
                        e.stopPropagation();
                        onReveal(w.id);
                      }}
                    >
                      <FolderOpen size={12} />
                    </button>
                    <button
                      type="button"
                      className="icon-btn xs ws-remove"
                      title={t('workspace.forgetTitle')}
                      aria-label={t('workspace.forgetAria', { name: w.displayName })}
                      onClick={(e) => {
                        e.stopPropagation();
                        onForget(w.id);
                      }}
                    >
                      <X size={12} />
                    </button>
                  </div>
                </div>
              );
            })}
          </ScrollArea>
          <div className="ws-menu-foot">
            <button
              type="button"
              className="ws-add-btn"
              onClick={(e) => {
                closeMenu(false, e.detail === 0);
                onAdd();
              }}
            >
              <FolderPlus size={14} />
              <span>{t('workspace.addEllipsis')}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
