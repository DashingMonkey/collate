import { Fragment, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Cpu, Files, Search, Settings2 } from 'lucide-react';
import type { ModelSelection, Profile } from '../../shared/types';
import {
  formatContextTokens,
  isProfileReady,
  isThinkingActiveMode,
  modelContextTokens,
  profileModels,
  resolveEffectiveModelConfig,
  thinkingEffortShortKey,
} from '../../shared/models';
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
import { encodeModelChoice } from '../workbench';
import { ScrollArea } from './ScrollArea';

interface SwitchTooltipCoords {
  left: number;
  top: number;
}

const TIP_VIEWPORT_MARGIN = 8;
const TIP_OFFSET = 6;
const TIP_ESTIMATED_WIDTH = 220;

function clampSwitchTooltipCoords(anchor: DOMRect, width: number, height: number): SwitchTooltipCoords {
  const idealLeft = anchor.right - width;
  const left = Math.max(
    TIP_VIEWPORT_MARGIN,
    Math.min(idealLeft, window.innerWidth - width - TIP_VIEWPORT_MARGIN),
  );
  const fitsAbove = anchor.top - TIP_OFFSET - height >= TIP_VIEWPORT_MARGIN;
  const top = fitsAbove
    ? anchor.top - height - TIP_OFFSET
    : Math.min(
        anchor.bottom + TIP_OFFSET,
        Math.max(TIP_VIEWPORT_MARGIN, window.innerHeight - height - TIP_VIEWPORT_MARGIN),
      );
  return { left, top };
}

/**
 * 顶部审查工具栏单层模型选择器：
 * - 按模型服务商分组展示已启用模型，附带凭据就绪状态与上下文/思考能力标签；
 * - 下拉顶栏内置轻量「多选」开关（悬停显示独立审查提示），开启后可勾选多个模型分别独立生成报告；
 * - 复用 Select / WorkspaceSwitcher 的 Portal + Top-Layer + 滑移高亮胶囊交互；
 * - 底部始终保留直达「设置 → 模型服务」的配置入口。
 */
export function ModelPicker({
  profiles,
  profileId,
  activeModel,
  multiSelectEnabled = false,
  selectedModels,
  onSelect,
  onToggleMultiSelect,
  onToggleModel,
  onConfigure,
  disabled,
}: {
  profiles: Profile[];
  profileId: string;
  activeModel: string;
  multiSelectEnabled?: boolean;
  selectedModels?: ModelSelection[];
  onSelect: (profileId: string, model: string) => void;
  onToggleMultiSelect?: (enabled: boolean) => void;
  onToggleModel?: (profileId: string, model: string) => void;
  onConfigure: () => void;
  disabled?: boolean;
}) {
  const { t } = useTranslation(['workbench', 'settings']);
  const switchTipId = useId();
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState('');
  const [active, setActive] = useState(0);
  const [layout, setLayout] = useState<FloatingMenuLayout | null>(null);
  const [switchTipOpen, setSwitchTipOpen] = useState(false);
  const [switchTipCoords, setSwitchTipCoords] = useState<SwitchTooltipCoords>({
    left: TIP_VIEWPORT_MARGIN,
    top: TIP_VIEWPORT_MARGIN,
  });

  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const hoverPillRef = useRef<HTMLSpanElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const switchBtnRef = useRef<HTMLButtonElement>(null);
  const configBtnRef = useRef<HTMLButtonElement>(null);
  const switchTipRef = useRef<HTMLSpanElement>(null);
  const viaKeyboardRef = useRef(false);
  const layoutRef = useRef<FloatingMenuLayout | null>(null);
  const syncLayoutRef = useRef<() => FloatingMenuLayout | null>(() => null);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);
  const { mounted, finishExit } = usePresence(open, 240);

  const supportsMulti = Boolean(onToggleMultiSelect && onToggleModel);
  const multiOn = supportsMulti && multiSelectEnabled;

  const currentProfile = useMemo(() => profiles.find((p) => p.id === profileId), [profiles, profileId]);
  const currentReady = useMemo(
    () => (currentProfile ? isProfileReady(currentProfile) : false),
    [currentProfile],
  );
  const activeChoiceKey = encodeModelChoice(profileId, activeModel);

  const selectedKeySet = useMemo(() => {
    const set = new Set<string>();
    if (multiOn && selectedModels && selectedModels.length > 0) {
      for (const item of selectedModels) {
        set.add(encodeModelChoice(item.profileId, item.model));
      }
    } else if (profileId && activeModel) {
      set.add(activeChoiceKey);
    }
    return set;
  }, [multiOn, selectedModels, profileId, activeModel, activeChoiceKey]);

  const multiSelections = useMemo(
    () => (multiOn && selectedModels ? selectedModels : []),
    [multiOn, selectedModels],
  );
  const isMultiTrigger = multiOn && multiSelections.length > 1;
  const allMultiReady = useMemo(() => {
    if (!isMultiTrigger) return currentReady;
    const byId = new Map(profiles.map((p) => [p.id, p]));
    return multiSelections.every((item) => {
      const profile = byId.get(item.profileId);
      return profile ? isProfileReady(profile) : false;
    });
  }, [isMultiTrigger, currentReady, profiles, multiSelections]);

  const groups = useMemo(
    () =>
      profiles
        .map((profile) => ({
          profile,
          ready: isProfileReady(profile),
          models: profileModels(profile.config),
        }))
        .filter((group) => group.models.length > 0),
    [profiles],
  );

  const totalModels = useMemo(() => groups.reduce((sum, group) => sum + group.models.length, 0), [groups]);
  const showSearch = totalModels >= 6;
  const normalized = filter.trim().toLowerCase();

  const filteredGroups = useMemo(() => {
    if (!normalized) return groups;
    return groups
      .map((group) => {
        const providerHit = group.profile.name.toLowerCase().includes(normalized);
        const models = providerHit
          ? group.models
          : group.models.filter((model) => model.toLowerCase().includes(normalized));
        return { ...group, models };
      })
      .filter((group) => group.models.length > 0);
  }, [groups, normalized]);

  const flatChoices = useMemo(
    () =>
      filteredGroups.flatMap((group) =>
        group.models.map((model) => ({
          key: encodeModelChoice(group.profile.id, model),
          profileId: group.profile.id,
          model,
        })),
      ),
    [filteredGroups],
  );

  const closeMenu = useCallback((returnFocus = false, viaKeyboard = false) => {
    viaKeyboardRef.current = viaKeyboard;
    setSwitchTipOpen(false);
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
    const estimatedHeight = Math.min(
      400,
      Math.max(
        104,
        flatChoices.length * 32 +
          filteredGroups.length * 26 +
          (supportsMulti ? 34 : 0) +
          (showSearch ? 36 : 0) +
          48,
      ),
    );
    const measured = menu
      ? { width: menu.offsetWidth || 292, height: menu.scrollHeight + 2 }
      : { width: 292, height: estimatedHeight };
    const next = computeFloatingMenuLayout(
      triggerRect,
      { width: window.innerWidth, height: window.innerHeight },
      measured,
      {
        align: 'right',
        minWidth: 272,
        maxWidth: 360,
        maxHeight: 400,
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
  }, [flatChoices.length, filteredGroups.length, showSearch, supportsMulti]);
  syncLayoutRef.current = syncLayout;

  useEffect(() => {
    if (!open) setSwitchTipOpen(false);
  }, [open]);

  const showSwitchTip = useCallback((target: HTMLElement) => {
    const bounds = target.getBoundingClientRect();
    setSwitchTipCoords({
      left: Math.max(
        TIP_VIEWPORT_MARGIN,
        Math.min(
          bounds.right - TIP_ESTIMATED_WIDTH,
          window.innerWidth - TIP_ESTIMATED_WIDTH - TIP_VIEWPORT_MARGIN,
        ),
      ),
      top: Math.max(TIP_VIEWPORT_MARGIN, bounds.top - 34 - TIP_OFFSET),
    });
    setSwitchTipOpen(true);
  }, []);

  useLayoutEffect(() => {
    if (!switchTipOpen || !open) return;
    const node = switchTipRef.current;
    const anchorEl = switchBtnRef.current;
    if (!node || !anchorEl) return;
    if (typeof node.showPopover === 'function') {
      try {
        if (!node.matches(':popover-open')) node.showPopover();
      } catch {
        /* 退化为普通 fixed 定位 */
      }
    }
    const anchor = anchorEl.getBoundingClientRect();
    const box = node.getBoundingClientRect();
    if (box.width > 0 && box.height > 0) {
      setSwitchTipCoords(clampSwitchTooltipCoords(anchor, box.width, box.height));
    }
    return () => {
      if (typeof node.hidePopover === 'function') {
        try {
          if (node.matches(':popover-open')) node.hidePopover();
        } catch {
          /* 忽略已断开状态 */
        }
      }
    };
  }, [switchTipOpen, open]);

  useEffect(() => {
    if (!switchTipOpen) return;
    const hide = () => setSwitchTipOpen(false);
    window.addEventListener('scroll', hide, true);
    window.addEventListener('resize', hide);
    return () => {
      window.removeEventListener('scroll', hide, true);
      window.removeEventListener('resize', hide);
    };
  }, [switchTipOpen]);

  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      const target = e.target as Node;
      if (rootRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      closeMenu(false, false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeMenu(true, true);
      }
    };
    const onReposition = (e: Event) => {
      if (e.type === 'scroll' && menuRef.current?.contains(e.target as Node)) return;
      syncLayout();
    };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey);
    window.addEventListener('resize', onReposition);
    window.addEventListener('scroll', onReposition, true);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey);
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
        itemSelector: '.mp-item, .mp-config-btn',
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

  useEffect(() => {
    if (open && showSearch) {
      window.requestAnimationFrame(() => inputRef.current?.focus({ preventScroll: true }));
    } else if (!mounted && filter) {
      setFilter('');
    }
  }, [open, mounted, showSearch, filter]);

  const syncHoverPill = useCallback((idx: number) => {
    const list = listRef.current;
    const pill = hoverPillRef.current;
    if (!list || !pill) return;
    const item = list.querySelectorAll<HTMLElement>('.mp-item')[idx];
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
    const items = list?.querySelectorAll<HTMLElement>('.mp-item');
    const item = items?.[active] ?? null;
    if (!item) {
      if (hoverPillRef.current) hoverPillRef.current.style.opacity = '0';
      return;
    }
    scrollChildIntoView(list, item);
    syncHoverPill(active);
  }, [open, active, flatChoices, selectedKeySet, syncHoverPill]);

  useEffect(() => {
    if (!open) return;
    syncLayout();
  }, [open, normalized, multiOn, syncLayout]);

  function openMenu(viaKeyboard: boolean) {
    if (disabled) return;
    viaKeyboardRef.current = viaKeyboard;
    if (filter) setFilter('');
    const allChoices = groups.flatMap((group) =>
      group.models.map((model) => encodeModelChoice(group.profile.id, model)),
    );
    const idx = allChoices.indexOf(activeChoiceKey);
    setActive(Math.max(0, idx));
    syncLayout();
    setOpen(true);
  }

  function choose(targetProfileId: string, model: string, viaKeyboard = false) {
    if (multiOn && onToggleModel) {
      onToggleModel(targetProfileId, model);
      return;
    }
    onSelect(targetProfileId, model);
    closeMenu(viaKeyboard, viaKeyboard);
  }

  function onTriggerKeyDown(e: React.KeyboardEvent) {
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
      if (flatChoices.length === 0) return;
      setActive((a) => (a + 1) % flatChoices.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (flatChoices.length === 0) return;
      setActive((a) => (a - 1 + flatChoices.length) % flatChoices.length);
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      const target = flatChoices[active];
      if (target) choose(target.profileId, target.model, true);
    } else if (e.key === 'Tab') {
      if (!e.shiftKey) {
        if (supportsMulti && switchBtnRef.current) {
          e.preventDefault();
          switchBtnRef.current.focus({ preventScroll: true });
          return;
        }
        if (showSearch && inputRef.current) {
          e.preventDefault();
          inputRef.current.focus({ preventScroll: true });
          return;
        }
        if (configBtnRef.current) {
          e.preventDefault();
          configBtnRef.current.focus({ preventScroll: true });
          return;
        }
      }
      closeMenu(false, true);
    }
  }

  function onSwitchKeyDown(e: React.KeyboardEvent<HTMLButtonElement>) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (flatChoices.length === 0) return;
      setActive((a) => (a + 1) % flatChoices.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (flatChoices.length === 0) return;
      setActive((a) => (a - 1 + flatChoices.length) % flatChoices.length);
    } else if (e.key === 'Tab') {
      if (e.shiftKey) {
        e.preventDefault();
        closeMenu(true, true);
      } else if (showSearch && inputRef.current) {
        e.preventDefault();
        inputRef.current.focus({ preventScroll: true });
      } else if (configBtnRef.current) {
        e.preventDefault();
        configBtnRef.current.focus({ preventScroll: true });
      } else {
        closeMenu(false, true);
      }
    }
  }

  function onSearchKeyDown(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (flatChoices.length === 0) return;
      setActive((a) => (a + 1) % flatChoices.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (flatChoices.length === 0) return;
      setActive((a) => (a - 1 + flatChoices.length) % flatChoices.length);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const target = flatChoices[active];
      if (target) choose(target.profileId, target.model, true);
    } else if (e.key === 'Tab') {
      if (e.shiftKey) {
        if (supportsMulti && switchBtnRef.current) {
          e.preventDefault();
          switchBtnRef.current.focus({ preventScroll: true });
          return;
        }
        closeMenu(true, true);
      } else if (configBtnRef.current) {
        e.preventDefault();
        configBtnRef.current.focus({ preventScroll: true });
      } else {
        closeMenu(false, true);
      }
    }
  }

  function onConfigKeyDown(e: React.KeyboardEvent<HTMLButtonElement>) {
    if (e.key === 'Tab') {
      if (e.shiftKey) {
        if (showSearch && inputRef.current) {
          e.preventDefault();
          inputRef.current.focus({ preventScroll: true });
          return;
        }
        if (supportsMulti && switchBtnRef.current) {
          e.preventDefault();
          switchBtnRef.current.focus({ preventScroll: true });
          return;
        }
        e.preventDefault();
        closeMenu(true, true);
      } else {
        closeMenu(false, true);
      }
    }
  }

  const triggerLabel = isMultiTrigger
    ? t('workbench:workbench.multiModelCount', { count: multiSelections.length })
    : activeModel || currentProfile?.name || t('workbench:workbench.selectModelPlaceholder');
  const triggerTitle = isMultiTrigger
    ? multiSelections.map((item) => item.model).join(' · ')
    : currentProfile
      ? `${currentProfile.name}${activeModel ? ` · ${activeModel}` : ''}`
      : t('workbench:workbench.reviewModel');

  const switchTipText = t('workbench:workbench.multiModelSwitchTip');
  let optionCursor = 0;

  return (
    <div ref={rootRef} className={`xselect scope model-picker ${open ? 'open' : ''}`} title={triggerTitle}>
      <button
        ref={triggerRef}
        type="button"
        className={`xselect-btn mp-trigger${!currentProfile && !isMultiTrigger ? ' is-empty' : ''}`}
        aria-haspopup={supportsMulti ? 'dialog' : 'listbox'}
        aria-expanded={open}
        aria-label={t('workbench:workbench.reviewModel')}
        disabled={disabled}
        onClick={(e) => (open ? closeMenu(false, e.detail === 0) : openMenu(e.detail === 0))}
        onKeyDown={onTriggerKeyDown}
      >
        {isMultiTrigger ? (
          <Files size={13} className={`mp-multi-ic${allMultiReady ? '' : ' warn'}`} aria-hidden="true" />
        ) : currentProfile ? (
          <span className={`provider-dot ${currentReady ? 'ok' : 'warn'}`} aria-hidden="true" />
        ) : (
          <Cpu size={13} className="mp-empty-ic" aria-hidden="true" />
        )}
        <span className="xselect-value">{triggerLabel}</span>
        <ChevronDown size={13} className="xselect-chev" />
      </button>
      {mounted &&
        createPortal(
          <div
            ref={menuRef}
            popover="manual"
            className={`xselect-menu scope is-portaled mp-menu js-motion${multiOn ? ' is-multi' : ''}`}
            role="dialog"
            aria-label={t('workbench:workbench.modelListAria')}
            inert={!open}
            style={
              layout
                ? {
                    left: layout.left,
                    ...(layout.top !== undefined ? { top: layout.top } : {}),
                    ...(layout.bottom !== undefined ? { bottom: layout.bottom } : {}),
                    minWidth: layout.minWidth,
                    maxWidth: layout.maxWidth,
                    maxHeight: layout.maxHeight,
                    transformOrigin: layout.transformOrigin,
                  }
                : undefined
            }
          >
            {supportsMulti && (
              <div className="mp-head">
                <span className="mp-head-title">{t('workbench:workbench.modelListAria')}</span>
                <button
                  ref={switchBtnRef}
                  type="button"
                  role="switch"
                  aria-checked={multiOn}
                  aria-label={t('workbench:workbench.multiModelSwitchLabel')}
                  aria-describedby={switchTipOpen ? switchTipId : undefined}
                  className={`mp-multi-toggle${multiOn ? ' on' : ''}`}
                  disabled={disabled}
                  onClick={() => onToggleMultiSelect?.(!multiOn)}
                  onKeyDown={onSwitchKeyDown}
                  onMouseEnter={(e) => showSwitchTip(e.currentTarget)}
                  onMouseLeave={() => setSwitchTipOpen(false)}
                  onFocus={(e) => {
                    if (e.currentTarget.matches(':focus-visible')) showSwitchTip(e.currentTarget);
                  }}
                  onBlur={() => setSwitchTipOpen(false)}
                >
                  <span className="mp-multi-label">{t('workbench:workbench.multiModelSwitchLabel')}</span>
                  <span className={`switch mp-switch${multiOn ? ' on' : ''}`} aria-hidden="true">
                    <i />
                  </span>
                </button>
              </div>
            )}
            {showSearch && (
              <div className="ws-search">
                <Search size={12} />
                <input
                  ref={inputRef}
                  value={filter}
                  placeholder={t('workbench:workbench.filterModelsPlaceholder')}
                  onChange={(e) => {
                    setFilter(e.target.value);
                    setActive(0);
                  }}
                  onKeyDown={onSearchKeyDown}
                />
              </div>
            )}
            <ScrollArea
              layout="grow"
              viewportRef={listRef}
              viewportClassName="mp-list has-hover-pill"
              viewportProps={{
                role: 'listbox',
                'aria-label': t('workbench:workbench.modelListAria'),
                'aria-multiselectable': multiOn || undefined,
                onMouseLeave: () => {
                  if (hoverPillRef.current) hoverPillRef.current.style.opacity = '0';
                },
              }}
            >
              <span ref={hoverPillRef} className="menu-hover-pill" aria-hidden="true" />
              {filteredGroups.length === 0 ? (
                <div className="ws-empty">
                  {totalModels === 0
                    ? t('workbench:workbench.noProviderConfigured')
                    : t('workbench:workbench.noMatchingModels')}
                </div>
              ) : (
                filteredGroups.map((group) => (
                  <Fragment key={group.profile.id}>
                    <div className="mp-group-head" role="presentation">
                      <span className={`provider-dot ${group.ready ? 'ok' : 'warn'}`} aria-hidden="true" />
                      <span className="mp-group-name">{group.profile.name}</span>
                      {!group.ready && (
                        <span className="mp-group-warn">{t('workbench:workbench.providerNotReady')}</span>
                      )}
                    </div>
                    {group.models.map((model) => {
                      const idx = optionCursor++;
                      const choiceKey = encodeModelChoice(group.profile.id, model);
                      const selected = multiOn
                        ? selectedKeySet.has(choiceKey)
                        : choiceKey === activeChoiceKey;
                      const ctxLabel = formatContextTokens(modelContextTokens(group.profile.config, model));
                      const eff = resolveEffectiveModelConfig(group.profile.config, model);
                      const showThinking =
                        isThinkingActiveMode(eff.thinking) ||
                        (eff.thinking === 'default' && eff.supportsThinking);
                      const thinkingLabel = t(
                        thinkingEffortShortKey(eff.thinking) ?? 'settings:providers.thinkingTag',
                      );
                      return (
                        <button
                          type="button"
                          key={choiceKey}
                          role="option"
                          aria-selected={selected}
                          className={`xselect-item mp-item ${selected ? 'selected' : ''} ${idx === active ? 'active' : ''}`}
                          onMouseEnter={() => {
                            setActive(idx);
                            syncHoverPill(idx);
                          }}
                          onClick={(e) => choose(group.profile.id, model, e.detail === 0)}
                        >
                          {multiOn && (
                            <span className={`mp-check${selected ? ' on' : ''}`} aria-hidden="true">
                              {selected && <Check size={10} strokeWidth={2.75} />}
                            </span>
                          )}
                          <span className="mp-model-id mono">{model}</span>
                          {ctxLabel && <span className="model-cap-tag">{ctxLabel}</span>}
                          {showThinking && <span className="model-cap-tag accent">{thinkingLabel}</span>}
                          {!multiOn && <Check size={14} className="xcheck" />}
                        </button>
                      );
                    })}
                  </Fragment>
                ))
              )}
            </ScrollArea>
            <div className="ws-menu-foot">
              <button
                ref={configBtnRef}
                type="button"
                className="ws-add-btn mp-config-btn"
                onKeyDown={onConfigKeyDown}
                onClick={(e) => {
                  closeMenu(false, e.detail === 0);
                  onConfigure();
                }}
              >
                <Settings2 size={13} />
                <span>{t('workbench:workbench.configureProviderEllipsis')}</span>
              </button>
            </div>
          </div>,
          rootRef.current?.closest('dialog') ?? document.body,
        )}
      {open &&
        switchTipOpen &&
        createPortal(
          <span
            ref={switchTipRef}
            id={switchTipId}
            role="tooltip"
            popover="manual"
            className="info-tooltip mp-multi-tip"
            style={switchTipCoords}
          >
            {switchTipText}
          </span>,
          document.body,
        )}
    </div>
  );
}
