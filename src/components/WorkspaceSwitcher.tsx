import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  Check,
  ChevronDown,
  ChevronRight,
  FolderGit2,
  FolderOpen,
  FolderPlus,
  Pin,
  Search,
  Shield,
  ShieldCheck,
  X,
} from 'lucide-react';
import type { Workspace } from '../../shared/types';
import {
  animatePopoverEnter,
  animatePopoverExit,
  cancelAnimations,
  finishAnimations,
  usePresence,
} from '../motion';
import { fullPath, partitionWorkspaces } from '../workbench';
import { ScrollArea } from './ScrollArea';

export function WorkspaceSwitcher({
  workspaces,
  activeId,
  openedWorkspaces,
  windowLabel,
  platform,
  activeTrusted = false,
  canToggleTrust = false,
  onSelect,
  onAdd,
  onForget,
  onPin,
  onToggleTrust,
  onReveal,
}: {
  workspaces: Workspace[];
  activeId: string;
  openedWorkspaces?: Record<string, string>;
  windowLabel?: string;
  platform: string;
  activeTrusted?: boolean;
  canToggleTrust?: boolean;
  onSelect: (id: string) => void;
  onAdd: () => void;
  onForget: (id: string) => void;
  onPin?: (id: string) => void;
  onToggleTrust?: (workspaceId: string, nextTrusted: boolean) => void;
  onReveal: (id: string) => void;
}) {
  const { t } = useTranslation('workbench');
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState('');
  const [cliExpanded, setCliExpanded] = useState(false);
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
  const { userWorkspaces, cliWorkspaces } = useMemo(() => partitionWorkspaces(visible), [visible]);
  const matchesFilter = useCallback(
    (w: Workspace) =>
      !normalized ||
      w.displayName.toLowerCase().includes(normalized) ||
      fullPath(w.rootDisplayPath, platform).toLowerCase().includes(normalized),
    [normalized, platform],
  );
  const filteredUser = useMemo(() => userWorkspaces.filter(matchesFilter), [userWorkspaces, matchesFilter]);
  const filteredCli = useMemo(() => cliWorkspaces.filter(matchesFilter), [cliWorkspaces, matchesFilter]);
  const showCliRows =
    cliExpanded || Boolean(normalized && filteredCli.length > 0) || active?.origin === 'cli';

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
            {filteredUser.length === 0 && filteredCli.length === 0 && (
              <div className="ws-empty">
                {visible.length === 0 ? t('workspace.empty') : t('workspace.noMatch')}
              </div>
            )}
            {filteredUser.map((w) => {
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
            {filteredCli.length > 0 && (
              <div className="ws-cli-group">
                <button
                  type="button"
                  className="ws-cli-toggle"
                  aria-expanded={showCliRows}
                  onClick={() => setCliExpanded((v) => !v)}
                >
                  <ChevronRight size={12} className={`chev-rot ${showCliRows ? 'open' : ''}`} />
                  <span>{t('workspace.externalCliGroup')}</span>
                  <span className="ws-cli-count">{filteredCli.length}</span>
                </button>
                {showCliRows &&
                  filteredCli.map((w) => {
                    const selected = w.id === activeId;
                    const openedOwner = openedWorkspaces?.[w.id];
                    const openedElsewhere = Boolean(openedOwner && openedOwner !== windowLabel);
                    const displayPath = fullPath(w.rootDisplayPath, platform);
                    return (
                      <div
                        key={w.id}
                        className={`ws-row is-cli ${selected ? 'selected' : ''}`}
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
                              <span className="ws-cli-badge">CLI</span>
                              {openedElsewhere && (
                                <span className="ws-opened-badge">{t('workspace.openedInOtherWindow')}</span>
                              )}
                            </span>
                            <span className="ws-pick-path mono">{displayPath}</span>
                          </span>
                          <Check size={14} className="xcheck" />
                        </button>
                        <div className="ws-row-acts">
                          {onPin && (
                            <button
                              type="button"
                              className="icon-btn xs"
                              title={t('workspace.pinTitle')}
                              aria-label={t('workspace.pinAria', { name: w.displayName })}
                              onClick={(e) => {
                                e.stopPropagation();
                                onPin(w.id);
                              }}
                            >
                              <Pin size={12} />
                            </button>
                          )}
                          <button
                            type="button"
                            className="icon-btn xs"
                            title={
                              platform === 'darwin' ? t('workspace.revealMac') : t('workspace.revealOther')
                            }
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
              </div>
            )}
          </ScrollArea>
          <div className="ws-menu-foot">
            {active && canToggleTrust && onToggleTrust && (
              <>
                <button
                  type="button"
                  className={`ws-trust-btn ${activeTrusted ? 'is-trusted' : ''}`}
                  aria-pressed={activeTrusted}
                  title={t('workspace.agentTrustHint')}
                  onClick={() => onToggleTrust(active.id, !activeTrusted)}
                >
                  {activeTrusted ? <ShieldCheck size={14} /> : <Shield size={14} />}
                  <span>{t('workspace.agentTrustToggle')}</span>
                  <span className={`ws-trust-state ${activeTrusted ? 'on' : ''}`}>
                    {activeTrusted ? t('workspace.agentTrustOn') : t('workspace.agentTrustOff')}
                  </span>
                </button>
                <div className="ws-menu-sep" aria-hidden="true" />
              </>
            )}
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
