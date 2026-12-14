import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  AlertTriangle,
  Archive,
  ArrowLeft,
  Box,
  Check,
  Copy,
  Download,
  Edit3,
  ExternalLink,
  FolderOpen,
  Github,
  Globe,
  HelpCircle,
  Lock,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Terminal,
  Trash2,
  Users,
  X,
} from 'lucide-react';
import { formatAppError, resolveAiLocale } from '../../shared/i18n';
import {
  extractMarketplaceTags,
  filterMarketplaceItems,
  findInstalledMarketplaceSkill,
  formatCatalogVersion,
  formatMarketplacePinnedRef,
  isControlledMarketplaceTag,
  isMinAppVersionSatisfied,
  resolveLocalizedText,
} from '../../shared/marketplace';
import { defaultReviewTemplate, extractReviewTemplate } from '../../shared/rules';
import {
  normalizeSkillCap,
  type MarketplaceSkillItem,
  type MarketplaceTier,
  type Rule,
  type Skill,
  type SkillCapId,
  type SkillDependencyCheck,
} from '../../shared/types';
import { i18n } from '../i18n';
import { Collapsible } from './Collapsible';
import { confirmDialog } from './ConfirmDialog';
import { InfoTip } from './InfoTip';
import { Segmented } from './Segmented';
import {
  MOTION_EASE,
  REDUCED_FADE_MS,
  cancelAnimations,
  computeInsetClip,
  finishAnimations,
  isKeyboardModality,
  normalizeInsetClip,
  prefersReducedMotion,
  safeAnimate,
  snapshotRect,
  type RectSnapshot,
} from '../motion';
import { call, dateTime, useApp } from '../state';

const NATIVE_CAP_IDS = new Set<SkillCapId>(['readonly', 'subagent']);

function escapeAttr(value: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
    ? CSS.escape(value)
    : value.replace(/["\\]/g, '\\$&');
}

function CapIcon({ cap }: { cap: SkillCapId | null }) {
  if (cap === 'subagent') return <Users size={10} />;
  if (cap === 'bash') return <Terminal size={10} />;
  if (cap === 'write') return <Edit3 size={10} />;
  if (cap === 'interactive') return <HelpCircle size={10} />;
  if (cap === 'sandbox') return <Box size={10} />;
  return <Search size={10} />;
}

function CapChips({ caps }: { caps: string[] }) {
  const { t } = useTranslation('settings');
  return (
    <div className="caps">
      {caps.map((raw) => {
        const capId = normalizeSkillCap(raw);
        const label = capId ? t(`skills.caps.${capId}`) : raw;
        const isNative = capId ? NATIVE_CAP_IDS.has(capId) : false;
        return (
          <span key={raw} className={`cap ${isNative ? '' : 'need'}`}>
            <CapIcon cap={capId} /> {label}
          </span>
        );
      })}
    </div>
  );
}

function DependencySummary({ deps, pureRules }: { deps?: SkillDependencyCheck; pureRules?: boolean }) {
  const { t } = useTranslation('settings');
  const resolvedLocale = useApp((s) => s.resolvedLocale);
  if (
    pureRules ||
    !deps ||
    (!deps.hasScripts &&
      !deps.compatibility &&
      deps.manifestFiles.length === 0 &&
      deps.detectedTools.length === 0)
  ) {
    return null;
  }
  const sep = resolvedLocale === 'en' ? ', ' : '、';
  return (
    <div className="skill-dep info">
      <AlertTriangle size={12} />
      <div className="skill-dep-body">
        <div className="skill-dep-head">
          {deps.compatibility ? (
            <span>{t('skills.depDeclared', { compat: deps.compatibility })}</span>
          ) : (
            <span>
              {deps.hasScripts ? t('skills.depHasScripts') : t('skills.depDetected')}
              {deps.manifestFiles.length > 0
                ? resolvedLocale === 'en'
                  ? ` (${deps.manifestFiles.join(sep)})`
                  : `（${deps.manifestFiles.join(sep)}）`
                : ''}
            </span>
          )}
        </div>
        {deps.detectedTools.length > 0 && (
          <div className="skill-dep-tools">
            {deps.detectedTools.map((tool) => (
              <span key={tool.name} className={`dep-pill ${tool.available ? 'ok' : 'missing'}`}>
                {tool.name} {tool.available ? t('skills.depToolReady') : t('skills.depToolMissing')}
              </span>
            ))}
          </div>
        )}
        <small>{t('skills.depReadonlyScriptsNote')}</small>
      </div>
    </div>
  );
}

function openExternalUrl(url: string) {
  if (!/^https?:\/\//i.test(url)) return;
  void call(window.collate.app.openExternal({ url })).catch(useApp.getState().setError);
}

function openMarketplaceExternalUrl(url: string) {
  if (!/^https:\/\//i.test(url)) return;
  void call(window.collate.app.openExternal({ url })).catch(useApp.getState().setError);
}

function formatPinnedRefLabel(skill: Skill): string {
  if (skill.gitRef) {
    return skill.gitRef.length === 40 && /^[0-9a-f]{40}$/i.test(skill.gitRef)
      ? `#${skill.gitRef.slice(0, 7)}`
      : skill.gitRef;
  }
  if (skill.commitSha) return `#${skill.commitSha}`;
  if (skill.pinnedCommitSha) return `#${skill.pinnedCommitSha.slice(0, 7)}`;
  return '';
}

function shortGitLabel(skill: Skill): string {
  const raw = skill.origin || skill.gitUrl || '';
  return raw.replace(/^https?:\/\/(www\.)?/i, '');
}

function BuiltinDefaultCard({ template, onEdit }: { template: string; onEdit: () => void }) {
  const { t } = useTranslation('settings');
  return (
    <div className="skill skill-builtin" data-skill-card="builtin">
      <div className="skill-top">
        <span className="skill-ic">
          <ShieldCheck size={15} />
        </span>
        <span className="skill-name">{t('skills.builtinName')}</span>
        <span className="src">{t('skills.sources.builtin')}</span>
        <span className="src">{t('skills.builtinEngineBadge')}</span>
        <span className="spacer" />
        <button
          className="switch on"
          disabled
          title={t('skills.builtinAlwaysEnabled')}
          aria-label={t('skills.builtinAlwaysEnabledAria')}
        >
          <i />
        </button>
      </div>
      <div className="skill-desc">{t('skills.builtinDesc')}</div>
      {template && <div className="skill-prompt-preview">{template}</div>}
      <div className="skill-acts">
        <button className="btn small" data-skill-edit-btn onClick={onEdit}>
          <Edit3 size={12} />
          {t('skills.editBuiltinBtn')}
        </button>
      </div>
    </div>
  );
}

function BuiltinDependencySecurityCard() {
  const { t } = useTranslation('settings');
  return (
    <div className="skill skill-builtin" data-skill-card="builtin-dependency-security">
      <div className="skill-top">
        <span className="skill-ic">
          <ShieldAlert size={15} />
        </span>
        <span className="skill-name">{t('skills.builtinDepSecurityName')}</span>
        <span className="src">{t('skills.sources.builtin')}</span>
        <span className="src">{t('skills.builtinDepSecurityBadge')}</span>
        <span className="spacer" />
        <button
          className="switch on"
          disabled
          title={t('skills.builtinDepSecurityAlwaysEnabled')}
          aria-label={t('skills.builtinDepSecurityAlwaysEnabledAria')}
        >
          <i />
        </button>
      </div>
      <div className="skill-desc">{t('skills.builtinDepSecurityDesc')}</div>
      <div className="skill-origin-row">
        <Globe size={12} />
        <span>{t('skills.builtinDepSecurityPrivacyNote')}</span>
      </div>
    </div>
  );
}

function SkillCard({
  skill,
  busy,
  pulling,
  highlighted,
  onToggle,
  onRemove,
  onEdit,
  onPull,
}: {
  skill: Skill;
  busy: boolean;
  pulling: boolean;
  highlighted?: boolean;
  onToggle: () => void;
  onRemove: () => void;
  onEdit: () => void;
  onPull?: () => void;
}) {
  const { t } = useTranslation(['settings', 'common']);
  const isCustom = skill.source === 'custom';
  const isGit = skill.source === 'git';
  const isPinned = Boolean(skill.pinnedCommitSha);
  const gitHref = skill.origin?.startsWith('http') ? skill.origin : skill.gitUrl;
  const normalizedCaps = skill.caps.map((c) => normalizeSkillCap(c));
  const warn =
    !isCustom &&
    (normalizedCaps.includes('sandbox') ||
      normalizedCaps.includes('write') ||
      normalizedCaps.includes('bash'))
      ? t('settings:skills.warnReadonlyBoundary')
      : '';
  const sourceLabel = t(`settings:skills.sources.${skill.source}`, { defaultValue: skill.source });
  const tierBadge =
    skill.catalogTier === 'official'
      ? t('settings:skills.tierBadges.official')
      : skill.catalogTier === 'community'
        ? t('settings:skills.tierBadges.community')
        : null;
  const pinnedLabel = isPinned ? formatPinnedRefLabel(skill) : '';
  const versionBadge = formatCatalogVersion(skill.catalogVersion);
  return (
    <div
      className={`skill ${!skill.enabled ? 'is-disabled' : ''} ${highlighted ? 'is-highlight' : ''}`.trim()}
      data-skill-card={skill.id}
    >
      <div className="skill-top">
        <span className="skill-ic">
          {skill.catalogTier === 'official' ? <Sparkles size={15} /> : <ShieldCheck size={15} />}
        </span>
        <span className="skill-name">{skill.name}</span>
        {tierBadge ? (
          <span className={`src ${skill.catalogTier === 'official' ? 'is-official' : ''}`.trim()}>
            {tierBadge}
          </span>
        ) : (
          <span className="src">{sourceLabel}</span>
        )}
        {versionBadge && <span className="src mono">{versionBadge}</span>}
        {skill.commitSha && <span className="src mono">#{skill.commitSha}</span>}
        <span className="spacer" />
        <button
          className={`switch ${skill.enabled ? 'on' : ''}`}
          title={skill.enabled ? t('settings:skills.statusEnabled') : t('settings:skills.statusDisabled')}
          aria-label={t(skill.enabled ? 'settings:skills.disableAria' : 'settings:skills.enableAria', {
            name: skill.name,
          })}
          disabled={busy}
          onClick={onToggle}
        >
          <i />
        </button>
      </div>
      <div className="skill-desc">{skill.description || t('settings:skills.noDesc')}</div>
      {isGit && gitHref && (
        <div className="skill-origin-row">
          <Github size={12} />
          <button
            type="button"
            className="skill-link mono"
            title={gitHref}
            onClick={() => openExternalUrl(gitHref)}
          >
            <span>{shortGitLabel(skill)}</span>
            <ExternalLink size={11} />
          </button>
          <span className="spacer" />
          <span className="skill-sync-time">
            {t('settings:skills.syncedAt', { time: dateTime(skill.updatedAt) })}
          </span>
        </div>
      )}
      {!isGit && skill.origin && (
        <div className="skill-origin-row mono">
          <FolderOpen size={12} />
          <span className="skill-origin-text" title={skill.origin}>
            {skill.origin}
          </span>
        </div>
      )}
      <CapChips caps={skill.caps} />
      <DependencySummary deps={skill.dependencies} pureRules={isCustom} />
      {warn && (
        <div className="skill-warn">
          <AlertTriangle size={12} />
          <span>{warn}</span>
        </div>
      )}
      <div className="skill-acts">
        <button className="btn small" data-skill-edit-btn disabled={busy} onClick={onEdit}>
          <Edit3 size={12} />
          {t('common:actions.edit')}
        </button>
        {isPinned ? (
          <span className="skill-pinned-pill mono">
            <Lock size={11} />
            {t('settings:skills.pinnedBadge', { ref: pinnedLabel })}
          </span>
        ) : (
          onPull && (
            <button className="btn small" disabled={busy} onClick={onPull}>
              <RefreshCw size={12} className={pulling ? 'spin' : ''} />
              {pulling ? t('settings:skills.pulling') : t('settings:skills.pullUpdate')}
            </button>
          )
        )}
        <span className="spacer" />
        <button className="btn small danger" disabled={busy} onClick={onRemove}>
          <Trash2 size={12} /> {t('common:actions.remove')}
        </button>
      </div>
    </div>
  );
}

function MarketplaceSkillCard({
  item,
  installed,
  installing,
  hasGit,
  appVersion,
  onInstall,
  onManage,
  onSelectTag,
}: {
  item: MarketplaceSkillItem;
  installed?: Skill;
  installing: boolean;
  hasGit: boolean;
  appVersion?: string;
  onInstall: (item: MarketplaceSkillItem) => void;
  onManage: (skill: Skill) => void;
  onSelectTag: (tag: string) => void;
}) {
  const { t } = useTranslation('settings');
  const resolvedLocale = useApp((s) => s.resolvedLocale);
  const name = resolveLocalizedText(item.name, resolvedLocale) || item.id;
  const description = resolveLocalizedText(item.description, resolvedLocale);
  const compatible = isMinAppVersionSatisfied(item.minAppVersion, appVersion);
  const normalizedCaps = item.caps.map((c) => normalizeSkillCap(c));
  const hasBoundaryCaps =
    normalizedCaps.includes('bash') || normalizedCaps.includes('write') || normalizedCaps.includes('sandbox');
  const sep = resolvedLocale === 'en' ? ', ' : '、';
  const sourceHref = item.homepage || item.gitUrl;

  const translateTag = (tag: string) =>
    isControlledMarketplaceTag(tag) ? t(`skills.marketplace.tags.${tag}`) : tag;
  const versionBadge = formatCatalogVersion(item.version);

  return (
    <div className="skill mp-card" data-marketplace-card={item.id}>
      <div className="skill-top">
        <span className="skill-ic">
          {item.tier === 'official' ? <Sparkles size={15} /> : <ShieldCheck size={15} />}
        </span>
        <span className="skill-name">{name}</span>
        <span className={`src ${item.tier === 'official' ? 'is-official' : ''}`.trim()}>
          {item.tier === 'official'
            ? t('skills.marketplace.tierOfficial')
            : t('skills.marketplace.tierCommunity')}
        </span>
        {versionBadge && <span className="src mono">{versionBadge}</span>}
        <span className="spacer" />
        <span className="mp-meta">
          <span>{item.author}</span>
          <span className="mp-meta-sep" aria-hidden="true">
            ·
          </span>
          <span className="mono">{item.license}</span>
        </span>
      </div>
      {description && <div className="skill-desc">{description}</div>}
      <div className="mp-chip-row">
        {item.tags.map((tag) => (
          <button key={tag} type="button" className="mp-tag" onClick={() => onSelectTag(tag)}>
            {translateTag(tag)}
          </button>
        ))}
        <CapChips caps={item.caps} />
      </div>
      {item.requires.length > 0 ? (
        <div className="skill-warn">
          <AlertTriangle size={12} />
          <span>
            {t('skills.marketplace.readonlyNoticeWithRequires', {
              tools: item.requires.join(sep),
            })}
          </span>
        </div>
      ) : (
        hasBoundaryCaps && (
          <div className="skill-warn">
            <AlertTriangle size={12} />
            <span>{t('skills.marketplace.readonlyNotice')}</span>
          </div>
        )
      )}
      <div className="skill-acts mp-acts">
        <button
          type="button"
          className="btn small ghost"
          onClick={() => openMarketplaceExternalUrl(sourceHref)}
        >
          <ExternalLink size={12} />
          {t('skills.marketplace.viewSource')}
        </button>
        <span className="spacer" />
        {installing ? (
          <button type="button" className="btn small primary" disabled>
            <span className="spinner sm" />
            {t('skills.marketplace.installing')}
          </button>
        ) : installed ? (
          <div className="mp-installed-group">
            <span className={`mp-status ${installed.enabled ? 'ok' : 'muted'}`}>
              {installed.enabled && <Check size={11} />}
              {installed.enabled
                ? t('skills.marketplace.installedBadge')
                : t('skills.marketplace.disabledBadge')}
            </span>
            <button type="button" className="btn small" onClick={() => onManage(installed)}>
              {t('skills.marketplace.manageBtn')}
            </button>
          </div>
        ) : !compatible && item.minAppVersion ? (
          <button type="button" className="btn small" disabled>
            {t('skills.marketplace.requiresNewerApp', { version: item.minAppVersion })}
          </button>
        ) : (
          <button
            type="button"
            className="btn small primary"
            disabled={!hasGit}
            onClick={() => onInstall(item)}
          >
            <Download size={12} />
            {t('skills.marketplace.installBtn')}
          </button>
        )}
      </div>
    </div>
  );
}

type EditorMode =
  | { kind: 'none' }
  | { kind: 'builtin' }
  | { kind: 'create' }
  | { kind: 'edit'; skill: Skill; content: string };

type MorphPhase = 'list' | 'opening' | 'open' | 'closing';

type SkillsView = 'installed' | 'marketplace';

export function SkillsSettings({ onOpenGitSettings }: { onOpenGitSettings?: () => void } = {}) {
  const { t } = useTranslation(['settings', 'common']);
  const skills = useApp((s) => s.skills);
  const capabilities = useApp((s) => s.capabilities);
  const marketplaceCatalog = useApp((s) => s.marketplaceCatalog);
  const marketplaceLoading = useApp((s) => s.marketplaceLoading);
  const marketplaceRefreshing = useApp((s) => s.marketplaceRefreshing);
  const installingCatalogIds = useApp((s) => s.installingCatalogIds);
  const resolvedLocale = useApp((s) => s.resolvedLocale);
  const aiLanguage = useApp((s) => s.aiLanguage);
  const aiLocale = resolveAiLocale(aiLanguage, resolvedLocale);

  const [view, setView] = useState<SkillsView>('installed');
  const [searchQuery, setSearchQuery] = useState('');
  const [tierFilter, setTierFilter] = useState<'all' | MarketplaceTier>('all');
  const [tagFilter, setTagFilter] = useState<string | null>(null);
  const [highlightSkillId, setHighlightSkillId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pullingId, setPullingId] = useState<string | null>(null);
  const [showGit, setShowGit] = useState(false);
  const gitImportId = useId();
  const [gitUrl, setGitUrl] = useState('');
  const [gitSub, setGitSub] = useState('');
  const [reviewRule, setReviewRule] = useState<Rule | null>(null);
  const [editor, setEditor] = useState<EditorMode>({ kind: 'none' });
  const [closingEditor, setClosingEditor] = useState<EditorMode | null>(null);
  const [phase, setPhase] = useState<MorphPhase>('list');
  const [overlayGeom, setOverlayGeom] = useState<{ top: number; minHeight: number }>({
    top: 0,
    minHeight: 0,
  });
  const [editName, setEditName] = useState('');
  const [editDesc, setEditDesc] = useState('');
  const [editContent, setEditContent] = useState('');

  const stageRef = useRef<HTMLDivElement>(null);
  const editorLayerRef = useRef<HTMLDivElement>(null);
  const sourceKeyRef = useRef<string>('builtin');
  const sourceRectRef = useRef<RectSnapshot | null>(null);
  const savedScrollRef = useRef(0);
  const interruptedClipRef = useRef<string | null>(null);
  const interruptedHeadTfRef = useRef<string>('none');
  const interruptedOpRef = useRef<number | null>(null);
  const animsRef = useRef<Animation[]>([]);
  const genRef = useRef(0);

  useEffect(() => {
    void useApp
      .getState()
      .loadSkills()
      .catch((e) => useApp.getState().setError(e));
    void call(window.collate.rules.get({ repoId: null, kind: 'review' }))
      .then((rule) => {
        setReviewRule(rule);
      })
      .catch((e) => useApp.getState().setError(e));
  }, []);

  useEffect(() => {
    if (view !== 'marketplace') return;
    void useApp
      .getState()
      .loadMarketplace()
      .catch((e) => useApp.getState().setError(e));
  }, [view]);

  useEffect(() => {
    if (view !== 'installed' || !highlightSkillId) return;
    let rafId = 0;
    const timer = window.setTimeout(() => {
      setHighlightSkillId(null);
    }, 1800);
    rafId = window.requestAnimationFrame(() => {
      const cardEl = stageRef.current?.querySelector<HTMLElement>(
        `[data-skill-card="${escapeAttr(highlightSkillId)}"]`,
      );
      cardEl?.scrollIntoView({
        block: 'nearest',
        behavior: prefersReducedMotion() ? 'auto' : 'smooth',
      });
    });
    return () => {
      window.cancelAnimationFrame(rafId);
      window.clearTimeout(timer);
    };
  }, [view, highlightSkillId]);

  const switchView = useCallback((nextView: SkillsView) => {
    setView(nextView);
    const scrollEl = stageRef.current?.closest<HTMLElement>('.settings-body') ?? null;
    if (scrollEl) scrollEl.scrollTop = 0;
  }, []);

  const translateMarketplaceTag = useCallback(
    (tag: string) => (isControlledMarketplaceTag(tag) ? t(`settings:skills.marketplace.tags.${tag}`) : tag),
    [t],
  );

  const marketplaceItems = useMemo(() => marketplaceCatalog?.items ?? [], [marketplaceCatalog]);
  const hasMultipleMarketplaceTiers = useMemo(
    () => new Set(marketplaceItems.map((it) => it.tier)).size > 1,
    [marketplaceItems],
  );
  const availableTags = useMemo(() => extractMarketplaceTags(marketplaceItems), [marketplaceItems]);

  useEffect(() => {
    if (tagFilter && !availableTags.includes(tagFilter)) {
      setTagFilter(null);
    }
  }, [availableTags, tagFilter]);
  useEffect(() => {
    if (!hasMultipleMarketplaceTiers && tierFilter !== 'all') {
      setTierFilter('all');
    }
  }, [hasMultipleMarketplaceTiers, tierFilter]);
  const filteredMarketplaceItems = useMemo(
    () =>
      filterMarketplaceItems(marketplaceItems, {
        query: searchQuery,
        tier: hasMultipleMarketplaceTiers ? tierFilter : 'all',
        tag: tagFilter,
        locale: resolvedLocale,
        translateTag: translateMarketplaceTag,
      }),
    [
      marketplaceItems,
      searchQuery,
      hasMultipleMarketplaceTiers,
      tierFilter,
      tagFilter,
      resolvedLocale,
      translateMarketplaceTag,
    ],
  );

  const handleInstallMarketplaceItem = useCallback(
    (item: MarketplaceSkillItem) => {
      if (item.tier === 'community') {
        const displayName = resolveLocalizedText(item.name, resolvedLocale) || item.id;
        const pinnedRef = formatMarketplacePinnedRef(item);
        void confirmDialog({
          title: t('settings:skills.marketplace.communityConfirmTitle', { name: displayName }),
          message: t('settings:skills.marketplace.communityConfirmMessage', {
            repo: item.gitUrl,
            ref: pinnedRef,
            license: item.license,
          }),
          confirmLabel: t('settings:skills.marketplace.communityConfirmBtn'),
          tone: 'warning',
        }).then((ok) => {
          if (!ok) return;
          void useApp
            .getState()
            .installMarketplaceSkill(item.id)
            .catch(() => {});
        });
        return;
      }
      void useApp
        .getState()
        .installMarketplaceSkill(item.id)
        .catch(() => {});
    },
    [resolvedLocale, t],
  );

  const handleManageInstalled = useCallback((skill: Skill) => {
    setHighlightSkillId(skill.id);
    setView('installed');
  }, []);

  useEffect(() => {
    return () => {
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
    };
  }, []);

  const builtinTemplate = reviewRule
    ? extractReviewTemplate(reviewRule.content, aiLocale)
    : defaultReviewTemplate(aiLocale);

  const captureScrollAndSource = useCallback((sourceKey: string) => {
    const stage = stageRef.current;
    const scrollEl = stage?.closest<HTMLElement>('.settings-body') ?? null;
    const scrollTop = scrollEl?.scrollTop ?? 0;
    const minHeight = scrollEl?.clientHeight ?? 0;
    const cardEl = stage?.querySelector<HTMLElement>(`[data-skill-card="${escapeAttr(sourceKey)}"]`) ?? null;
    savedScrollRef.current = scrollTop;
    sourceKeyRef.current = sourceKey;
    sourceRectRef.current = cardEl ? snapshotRect(cardEl.getBoundingClientRect()) : null;
    setOverlayGeom({ top: scrollTop, minHeight });
  }, []);

  const openEditor = useCallback(
    (nextMode: Exclude<EditorMode, { kind: 'none' }>, sourceKey: string) => {
      const layer = editorLayerRef.current;
      if (phase === 'closing' && layer) {
        interruptedClipRef.current = normalizeInsetClip(getComputedStyle(layer).clipPath, '8px');
        const head = layer.querySelector<HTMLElement>('.skill-editor-head');
        interruptedHeadTfRef.current = head ? getComputedStyle(head).transform : 'none';
        const op = parseFloat(getComputedStyle(layer).opacity);
        interruptedOpRef.current = Number.isFinite(op) ? op : null;
      } else {
        interruptedClipRef.current = null;
        interruptedHeadTfRef.current = 'none';
        interruptedOpRef.current = null;
        captureScrollAndSource(sourceKey);
      }
      genRef.current += 1;
      cancelAnimations(animsRef.current);
      animsRef.current = [];
      setClosingEditor(null);
      setEditor(nextMode);
      setPhase('opening');
    },
    [phase, captureScrollAndSource],
  );

  const closeEditor = useCallback(
    (overrideSourceKey?: string) => {
      if (phase === 'closing' || editor.kind === 'none') return;
      const layer = editorLayerRef.current;
      if (phase === 'opening' && layer) {
        interruptedClipRef.current = normalizeInsetClip(getComputedStyle(layer).clipPath, '8px');
        const head = layer.querySelector<HTMLElement>('.skill-editor-head');
        interruptedHeadTfRef.current = head ? getComputedStyle(head).transform : 'none';
        const op = parseFloat(getComputedStyle(layer).opacity);
        interruptedOpRef.current = Number.isFinite(op) ? op : null;
      } else {
        interruptedClipRef.current = null;
        interruptedHeadTfRef.current = 'none';
        interruptedOpRef.current = null;
      }
      if (overrideSourceKey) {
        sourceKeyRef.current = overrideSourceKey;
      }
      const scrollEl = stageRef.current?.closest<HTMLElement>('.settings-body') ?? null;
      setOverlayGeom({
        top: savedScrollRef.current,
        minHeight: scrollEl?.clientHeight ?? overlayGeom.minHeight,
      });
      setClosingEditor(editor);
      setEditor({ kind: 'none' });
      setPhase('closing');
    },
    [phase, editor, overlayGeom.minHeight],
  );

  // 卡片 ↔ 编辑器纯 GPU clip-path 共享元素形态切换（模式 a/b，零压扁、零双半透、零末帧闪回）
  useLayoutEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const scrollEl = stage.closest<HTMLElement>('.settings-body');
    if (phase === 'open') {
      if (scrollEl) scrollEl.scrollTop = 0;
      return;
    }
    const layer = editorLayerRef.current;
    if (!layer || (phase !== 'opening' && phase !== 'closing')) return;

    const myGen = ++genRef.current;
    cancelAnimations(animsRef.current);
    animsRef.current = [];

    const head = layer.querySelector<HTMLElement>('.skill-editor-head');
    const body = layer.querySelector<HTMLElement>('.skill-editor-body');
    const reduced = prefersReducedMotion();

    if (phase === 'opening') {
      const cardEl = stage.querySelector<HTMLElement>(
        `[data-skill-card="${escapeAttr(sourceKeyRef.current)}"]`,
      );
      const targetRect = cardEl ? cardEl.getBoundingClientRect() : sourceRectRef.current;
      const editorRect = layer.getBoundingClientRect();
      const endClip = 'inset(0px 0px 0px 0px round 8px)';
      const computed = targetRect ? computeInsetClip(targetRect, editorRect, '8px') : null;
      const startClip = interruptedClipRef.current ?? computed?.clip ?? endClip;
      const dyTop = computed?.top ?? 0;
      const fromOp = interruptedOpRef.current ?? 0;
      const fromHeadTf =
        interruptedHeadTfRef.current !== 'none'
          ? interruptedHeadTfRef.current
          : `translate3d(0, ${dyTop.toFixed(1)}px, 0)`;

      const active: Animation[] = [];
      const wait: Animation[] = [];

      if (reduced || !targetRect) {
        const a = safeAnimate(layer, [{ opacity: fromOp }, { opacity: 1 }], {
          duration: REDUCED_FADE_MS,
          easing: 'ease',
        });
        if (a) {
          active.push(a);
          wait.push(a);
        }
      } else {
        const total = 290;
        const bodyDelay = Math.round(total * 0.45);
        const clipA = safeAnimate(layer, [{ clipPath: startClip }, { clipPath: endClip }], {
          duration: total,
          easing: MOTION_EASE,
        });
        if (clipA) {
          active.push(clipA);
          wait.push(clipA);
        }
        if (fromOp < 0.99) {
          const opA = safeAnimate(layer, [{ opacity: fromOp }, { opacity: 1 }], {
            duration: Math.round(total * 0.24),
            easing: 'ease-out',
          });
          if (opA) active.push(opA);
        }
        if (head) {
          const hm = safeAnimate(head, [{ transform: fromHeadTf }, { transform: 'translate3d(0, 0, 0)' }], {
            duration: total,
            easing: MOTION_EASE,
          });
          const ho = safeAnimate(head, [{ opacity: 0 }, { opacity: 1 }], {
            delay: Math.round(total * 0.2),
            duration: Math.round(total * 0.45),
            easing: 'ease-out',
            fill: 'backwards',
          });
          if (hm) active.push(hm);
          if (ho) active.push(ho);
        }
        if (body) {
          const bo = safeAnimate(body, [{ opacity: 0 }, { opacity: 1 }], {
            delay: bodyDelay,
            duration: total - bodyDelay,
            easing: 'ease-out',
            fill: 'backwards',
          });
          if (bo) active.push(bo);
        }
      }

      animsRef.current = active;
      if (editor.kind === 'create') {
        layer.querySelector<HTMLInputElement>('input')?.focus({ preventScroll: true });
      } else if (isKeyboardModality()) {
        layer.querySelector<HTMLElement>('[data-skill-back-btn]')?.focus({ preventScroll: true });
      }

      const done = () => {
        if (genRef.current !== myGen) return;
        cancelAnimations(animsRef.current);
        animsRef.current = [];
        setPhase('open');
      };
      if (wait.length === 0) done();
      else void finishAnimations(wait).then(done);
      return;
    }

    // phase === 'closing'
    if (scrollEl) scrollEl.scrollTop = savedScrollRef.current;
    const cardEl = stage.querySelector<HTMLElement>(
      `[data-skill-card="${escapeAttr(sourceKeyRef.current)}"]`,
    );
    const targetRect = cardEl ? cardEl.getBoundingClientRect() : sourceRectRef.current;
    const editorRect = layer.getBoundingClientRect();
    const startClip = interruptedClipRef.current ?? 'inset(0px 0px 0px 0px round 8px)';
    const computed = targetRect ? computeInsetClip(targetRect, editorRect, '8px') : null;
    const endClip = computed?.clip ?? startClip;
    const dyTop = computed?.top ?? 0;
    const fromOp = interruptedOpRef.current ?? 1;
    const fromHeadTf =
      interruptedHeadTfRef.current !== 'none' ? interruptedHeadTfRef.current : 'translate3d(0, 0, 0)';

    const active: Animation[] = [];
    const wait: Animation[] = [];

    if (reduced || !targetRect) {
      const a = safeAnimate(layer, [{ opacity: fromOp }, { opacity: 0 }], {
        duration: REDUCED_FADE_MS,
        easing: 'ease',
        fill: 'forwards',
      });
      if (a) {
        active.push(a);
        wait.push(a);
      }
    } else {
      const total = 260;
      const fadeDelay = Math.round(total * 0.62);
      if (body) {
        const bo = safeAnimate(body, [{ opacity: 1 }, { opacity: 0 }], {
          duration: Math.round(total * 0.28),
          easing: 'ease-out',
          fill: 'forwards',
        });
        if (bo) active.push(bo);
      }
      if (head) {
        const hm = safeAnimate(
          head,
          [{ transform: fromHeadTf }, { transform: `translate3d(0, ${dyTop.toFixed(1)}px, 0)` }],
          { duration: total, easing: MOTION_EASE, fill: 'forwards' },
        );
        const ho = safeAnimate(head, [{ opacity: 1 }, { opacity: 0 }], {
          duration: Math.round(total * 0.36),
          easing: 'ease-out',
          fill: 'forwards',
        });
        if (hm) active.push(hm);
        if (ho) active.push(ho);
      }
      const clipA = safeAnimate(layer, [{ clipPath: startClip }, { clipPath: endClip }], {
        duration: total,
        easing: MOTION_EASE,
        fill: 'forwards',
      });
      const fadeA = safeAnimate(layer, [{ opacity: fromOp }, { opacity: 0 }], {
        delay: fadeDelay,
        duration: total - fadeDelay,
        easing: 'ease-out',
        fill: 'forwards',
      });
      if (clipA) {
        active.push(clipA);
        wait.push(clipA);
      }
      if (fadeA) {
        active.push(fadeA);
        wait.push(fadeA);
      }
    }

    animsRef.current = active;
    const done = () => {
      if (genRef.current !== myGen) return;
      // 保持 fill:'forwards' 直到卸载完成，避免在 React 提交前闪回一帧
      animsRef.current = [];
      setClosingEditor(null);
      setPhase('list');
      if (isKeyboardModality()) {
        window.requestAnimationFrame(() => {
          const focusCard = stageRef.current?.querySelector<HTMLElement>(
            `[data-skill-card="${escapeAttr(sourceKeyRef.current)}"]`,
          );
          const focusBtn =
            focusCard?.querySelector<HTMLElement>('[data-skill-edit-btn]') ??
            (focusCard?.matches('button') ? focusCard : null);
          focusBtn?.focus({ preventScroll: true });
        });
      }
    };
    if (wait.length === 0) done();
    else void finishAnimations(wait).then(done);
  }, [phase]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    try {
      await action();
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setBusy(false);
    }
  }

  function importSource(source: 'folder' | 'zip') {
    void run(async () => {
      const skill = await useApp.getState().importSkill({ source });
      useApp.getState().notify('success', t('settings:skills.importedToast', { name: skill.name }));
    });
  }

  function importGit() {
    if (!gitUrl.trim()) return;
    void run(async () => {
      const skill = await useApp.getState().importSkill({
        source: 'git',
        url: gitUrl.trim(),
        ...(gitSub.trim() ? { subpath: gitSub.trim() } : {}),
      });
      useApp.getState().notify('success', t('settings:skills.importedGitToast', { name: skill.name }));
      setGitUrl('');
      setGitSub('');
      setShowGit(false);
    });
  }

  async function openEditSkill(skill: Skill) {
    await run(async () => {
      const res = await call(window.collate.skills.read({ skillId: skill.id }));
      setEditName(res.skill.name);
      setEditDesc(res.skill.description);
      setEditContent(res.content);
      openEditor({ kind: 'edit', skill: res.skill, content: res.content }, skill.id);
    });
  }

  async function pullExisting(skill: Skill) {
    setPullingId(skill.id);
    try {
      await run(async () => {
        const updated = await useApp.getState().pullSkill(skill.id);
        useApp.getState().notify(
          'success',
          t('settings:skills.pulledToast', {
            name: updated.name,
            sha: updated.commitSha ? ` (#${updated.commitSha})` : '',
          }),
        );
        if (editor.kind === 'edit' && editor.skill.id === skill.id) {
          const res = await call(window.collate.skills.read({ skillId: updated.id }));
          setEditName(res.skill.name);
          setEditDesc(res.skill.description);
          setEditContent(res.content);
          setEditor({ kind: 'edit', skill: res.skill, content: res.content });
        }
      });
    } finally {
      setPullingId(null);
    }
  }

  const activeEditor = editor.kind !== 'none' ? editor : closingEditor;
  const showList = phase !== 'open';
  const editorAsOverlay = phase === 'opening' || phase === 'closing';

  function renderEditorContent(mode: Exclude<EditorMode, { kind: 'none' }>) {
    if (mode.kind === 'builtin') {
      return (
        <>
          <div className="skill-editor-head">
            <button className="btn small ghost" data-skill-back-btn onClick={() => closeEditor()}>
              <ArrowLeft size={13} />
              {t('settings:skills.backToList')}
            </button>
            <span className="set-title">{t('settings:skills.editBuiltinTitle')}</span>
          </div>
          <div className="skill-editor-body">
            <label>
              {t('settings:skills.promptBodyLabel')}
              <textarea
                className="template-editor"
                rows={13}
                value={editContent}
                onChange={(e) => setEditContent(e.target.value)}
              />
            </label>
            <div className="form-actions">
              <button
                className="btn primary"
                disabled={!reviewRule || busy || !editContent.trim()}
                onClick={() =>
                  void run(async () => {
                    const saved = await call(
                      window.collate.rules.save({
                        repoId: null,
                        kind: 'review',
                        expectedVersion: reviewRule!.bindingVersion,
                        content: { template: editContent.trim() },
                      }),
                    );
                    setReviewRule(saved);
                    closeEditor('builtin');
                    useApp.getState().notify('success', t('settings:skills.builtinSaved'));
                  })
                }
              >
                <Save size={13} />
                {t('settings:skills.savePrompt')}
              </button>
              <button
                className="btn"
                disabled={busy}
                onClick={() => setEditContent(defaultReviewTemplate(aiLocale))}
              >
                <RotateCcw size={13} />
                {t('settings:skills.restoreBuiltinDefault')}
              </button>
            </div>
          </div>
        </>
      );
    }

    if (mode.kind === 'create') {
      return (
        <>
          <div className="skill-editor-head">
            <button className="btn small ghost" data-skill-back-btn onClick={() => closeEditor()}>
              <ArrowLeft size={13} />
              {t('settings:skills.backToList')}
            </button>
            <span className="set-title">{t('settings:skills.createTitle')}</span>
          </div>
          <div className="skill-editor-body">
            <div className="field-pair">
              <label>
                {t('settings:skills.skillNameLabel')}
                <input
                  value={editName}
                  onChange={(e) => setEditName(e.target.value)}
                  placeholder={t('settings:skills.skillNamePlaceholder')}
                />
              </label>
              <label>
                {t('settings:skills.shortDescLabel')}
                <input
                  value={editDesc}
                  onChange={(e) => setEditDesc(e.target.value)}
                  placeholder={t('settings:skills.shortDescPlaceholder')}
                />
              </label>
            </div>
            <label>
              {t('settings:skills.promptMarkdownLabel')}
              <textarea
                className="template-editor"
                rows={10}
                value={editContent}
                onChange={(e) => setEditContent(e.target.value)}
                placeholder={t('settings:skills.promptMarkdownPlaceholder')}
              />
            </label>
            <div className="form-actions">
              <button
                className="btn primary"
                disabled={busy || !editName.trim() || !editContent.trim()}
                onClick={() =>
                  void run(async () => {
                    const created = await useApp.getState().createSkill({
                      name: editName.trim(),
                      description: editDesc.trim(),
                      content: editContent.trim(),
                    });
                    closeEditor(created.id);
                    useApp
                      .getState()
                      .notify('success', t('settings:skills.createdToast', { name: created.name }));
                  })
                }
              >
                <Plus size={13} />
                {t('settings:skills.createBtn')}
              </button>
            </div>
          </div>
        </>
      );
    }

    const { skill } = mode;
    const isGit = skill.source === 'git';
    const isPinned = Boolean(skill.pinnedCommitSha);
    const gitHref = skill.origin?.startsWith('http') ? skill.origin : skill.gitUrl;
    const sourceLabel = t(`settings:skills.sources.${skill.source}`, { defaultValue: skill.source });
    const tierBadge =
      skill.catalogTier === 'official'
        ? t('settings:skills.tierBadges.official')
        : skill.catalogTier === 'community'
          ? t('settings:skills.tierBadges.community')
          : null;
    const pinnedLabel = isPinned ? formatPinnedRefLabel(skill) : '';
    const versionBadge = formatCatalogVersion(skill.catalogVersion);
    return (
      <>
        <div className="skill-editor-head">
          <button className="btn small ghost" data-skill-back-btn onClick={() => closeEditor()}>
            <ArrowLeft size={13} />
            {t('settings:skills.backToList')}
          </button>
          <span className="set-title">{skill.name}</span>
          {tierBadge ? (
            <span className={`src ${skill.catalogTier === 'official' ? 'is-official' : ''}`.trim()}>
              {tierBadge}
            </span>
          ) : (
            <span className="src">{sourceLabel}</span>
          )}
          {versionBadge && <span className="src mono">{versionBadge}</span>}
          {skill.commitSha && <span className="src mono">#{skill.commitSha}</span>}
        </div>
        <div className="skill-editor-body">
          {skill.catalogId && (
            <div className="skill-catalog-id-row">
              <span className="skill-catalog-id-label">{t('settings:skills.catalogIdLabel')}</span>
              <code className="skill-catalog-id-code mono">{skill.catalogId}</code>
              <button
                type="button"
                className="btn small ghost"
                onClick={() => {
                  void call(window.collate.app.copy({ text: skill.catalogId! }))
                    .then(() => {
                      useApp.getState().notify('success', t('settings:skills.catalogIdCopiedToast'));
                    })
                    .catch(useApp.getState().setError);
                }}
              >
                <Copy size={11} />
                {t('settings:skills.copyCatalogId')}
              </button>
            </div>
          )}
          {isGit && gitHref && (
            <div className="skill-origin-row">
              <Github size={12} />
              <button type="button" className="skill-link mono" onClick={() => openExternalUrl(gitHref)}>
                <span>{gitHref}</span>
                <ExternalLink size={11} />
              </button>
            </div>
          )}
          <DependencySummary deps={skill.dependencies} pureRules={skill.source === 'custom'} />
          <div className="field-pair">
            <label>
              {t('settings:skills.displayNameLabel')}
              <input value={editName} onChange={(e) => setEditName(e.target.value)} />
            </label>
            <label>
              {t('settings:skills.descLabel')}
              <input
                value={editDesc}
                onChange={(e) => setEditDesc(e.target.value)}
                placeholder={t('settings:skills.descPlaceholder')}
              />
            </label>
          </div>
          <label>
            {t('settings:skills.skillMdLabel')}
            <textarea
              className="template-editor"
              rows={10}
              value={editContent}
              onChange={(e) => setEditContent(e.target.value)}
              spellCheck={false}
            />
          </label>
          <div className="form-actions">
            <button
              className="btn primary"
              disabled={busy || !editName.trim()}
              onClick={() =>
                void run(async () => {
                  const updated = await useApp.getState().updateSkill({
                    skillId: skill.id,
                    name: editName.trim(),
                    description: editDesc.trim(),
                    content: editContent,
                  });
                  setEditor({ kind: 'edit', skill: updated, content: editContent });
                  useApp.getState().notify('success', t('settings:skills.savedToast'));
                })
              }
            >
              <Save size={13} />
              {t('settings:skills.saveChanges')}
            </button>
            {isGit && !isPinned && (
              <button className="btn" disabled={busy} onClick={() => void pullExisting(skill)}>
                <RefreshCw size={13} className={pullingId === skill.id ? 'spin' : ''} />
                {t('settings:skills.pullUpdate')}
              </button>
            )}
            {isPinned && (
              <span className="skill-pinned-pill mono">
                <Lock size={11} />
                {t('settings:skills.pinnedBadge', { ref: pinnedLabel })}
              </span>
            )}
            {(skill.customName || skill.customDescription) && skill.source !== 'custom' && (
              <button
                className="btn ghost"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    const updated = await useApp.getState().updateSkill({
                      skillId: skill.id,
                      resetMeta: true,
                    });
                    setEditName(updated.name);
                    setEditDesc(updated.description);
                    setEditor({ kind: 'edit', skill: updated, content: editContent });
                    useApp.getState().notify('success', t('settings:skills.resetMetaToast'));
                  })
                }
              >
                <RotateCcw size={13} />
                {t('settings:skills.resetMetaBtn')}
              </button>
            )}
          </div>
        </div>
      </>
    );
  }

  const hasGit = Boolean(capabilities?.git);
  const hasActiveMarketplaceFilter =
    searchQuery.trim().length > 0 || tierFilter !== 'all' || tagFilter !== null;

  return (
    <div ref={stageRef} className="skills-stage">
      <div className="settings-application skills-page" hidden={!showList} inert={phase !== 'list'}>
        <div className="skills-view-bar">
          <Segmented role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={view === 'installed'}
              className={view === 'installed' ? 'active' : ''}
              onClick={() => switchView('installed')}
            >
              {t('settings:skills.marketplace.tabInstalled', { count: skills.length })}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={view === 'marketplace'}
              className={view === 'marketplace' ? 'active' : ''}
              onClick={() => switchView('marketplace')}
            >
              <Sparkles size={12} />
              {t('settings:skills.marketplace.tabMarketplace')}
            </button>
          </Segmented>
          <InfoTip text={t('settings:skills.marketplace.readonlyInfoTip')} />
          <span className="spacer" />
          {view === 'marketplace' && marketplaceCatalog?.updatedAt && (
            <span className="mp-updated-hint">
              {t('settings:skills.marketplace.sourceUpdated', {
                time: dateTime(marketplaceCatalog.updatedAt),
              })}
            </span>
          )}
        </div>

        {view === 'installed' ? (
          <>
            <div className="import-bar">
              <button
                className="btn small primary"
                data-skill-card="create"
                disabled={busy}
                onClick={() => {
                  setEditName('');
                  setEditDesc('');
                  setEditContent('');
                  openEditor({ kind: 'create' }, 'create');
                }}
              >
                <Plus size={12} /> {t('settings:skills.newRuleSkill')}
              </button>
              <button
                className="btn small"
                aria-expanded={showGit}
                aria-controls={showGit ? gitImportId : undefined}
                disabled={busy}
                onClick={() => setShowGit((v) => !v)}
              >
                <Github size={12} /> {t('settings:skills.importGit')}
              </button>
              <button className="btn small" disabled={busy} onClick={() => importSource('zip')}>
                <Archive size={12} /> {t('settings:skills.importZip')}
              </button>
              <button className="btn small" disabled={busy} onClick={() => importSource('folder')}>
                <FolderOpen size={12} /> {t('settings:skills.importFolder')}
              </button>
            </div>
            <Collapsible open={showGit} id={gitImportId}>
              <div className="git-row">
                <input
                  placeholder={t('settings:skills.gitUrlPlaceholder')}
                  value={gitUrl}
                  onChange={(e) => setGitUrl(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && gitUrl.trim()) importGit();
                  }}
                />
                <input
                  className="git-sub-input"
                  placeholder={t('settings:skills.gitSubpathPlaceholder')}
                  value={gitSub}
                  onChange={(e) => setGitSub(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && gitUrl.trim()) importGit();
                  }}
                />
                <button className="btn small primary" disabled={busy || !gitUrl.trim()} onClick={importGit}>
                  {t('settings:skills.pullImport')}
                </button>
              </div>
            </Collapsible>
            {busy && !pullingId && (
              <div className="side-empty side-loading">
                <span className="spinner sm" />
                {t('common:actions.processing')}
              </div>
            )}
            <BuiltinDefaultCard
              template={builtinTemplate}
              onEdit={() => {
                setEditContent(builtinTemplate);
                openEditor({ kind: 'builtin' }, 'builtin');
              }}
            />
            <BuiltinDependencySecurityCard />
            {skills.map((skill) => (
              <SkillCard
                key={skill.id}
                skill={skill}
                busy={busy}
                pulling={pullingId === skill.id}
                highlighted={highlightSkillId === skill.id}
                onToggle={() => void run(() => useApp.getState().toggleSkill(skill.id, !skill.enabled))}
                onEdit={() => void openEditSkill(skill)}
                onPull={
                  skill.source === 'git' && !skill.pinnedCommitSha
                    ? () => void pullExisting(skill)
                    : undefined
                }
                onRemove={() => {
                  void confirmDialog({
                    title: t('common:actions.remove'),
                    message: t('settings:skills.removeConfirm', { name: skill.name }),
                    confirmLabel: t('common:actions.remove'),
                    tone: 'danger',
                  }).then((ok) => {
                    if (!ok) return;
                    void run(async () => {
                      await useApp.getState().removeSkill(skill.id);
                      useApp.getState().notify('success', t('settings:skills.removedToast'));
                    });
                  });
                }}
              />
            ))}
          </>
        ) : (
          <div className="mp-view">
            {!hasGit && (
              <div className="mp-banner warn">
                <AlertTriangle size={14} />
                <div className="mp-banner-body">
                  <strong>{t('settings:skills.marketplace.gitRequiredTitle')}</strong>
                  <span>{t('settings:skills.marketplace.gitRequiredDesc')}</span>
                </div>
                {onOpenGitSettings && (
                  <button type="button" className="btn small" onClick={onOpenGitSettings}>
                    {t('settings:skills.marketplace.openGitSettings')}
                  </button>
                )}
              </div>
            )}

            {marketplaceCatalog?.warningCode && (
              <div className="mp-banner info">
                <AlertTriangle size={14} />
                <div className="mp-banner-body">
                  <span>{t(`settings:skills.marketplace.warnings.${marketplaceCatalog.warningCode}`)}</span>
                </div>
                <button
                  type="button"
                  className="btn small"
                  disabled={marketplaceRefreshing}
                  onClick={() =>
                    void useApp
                      .getState()
                      .loadMarketplace({ forceRefresh: true })
                      .catch((e) => useApp.getState().setError(e))
                  }
                >
                  <RefreshCw size={12} className={marketplaceRefreshing ? 'spin' : ''} />
                  {t('settings:skills.marketplace.retryBtn')}
                </button>
              </div>
            )}

            <div className="mp-toolbar">
              <div className="mp-search">
                <Search size={13} className="mp-search-ic" aria-hidden="true" />
                <input
                  type="text"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape' && searchQuery) {
                      e.preventDefault();
                      e.stopPropagation();
                      setSearchQuery('');
                    }
                  }}
                  placeholder={t('settings:skills.marketplace.searchPlaceholder')}
                />
                {searchQuery && (
                  <button
                    type="button"
                    className="mp-search-clear"
                    aria-label={t('settings:skills.marketplace.clearSearchAria')}
                    onClick={() => setSearchQuery('')}
                  >
                    <X size={12} />
                  </button>
                )}
              </div>

              {hasMultipleMarketplaceTiers && (
                <Segmented className="compact">
                  <button
                    type="button"
                    className={tierFilter === 'all' ? 'active' : ''}
                    onClick={() => setTierFilter('all')}
                  >
                    {t('settings:skills.marketplace.filterAll')}
                  </button>
                  <button
                    type="button"
                    className={tierFilter === 'official' ? 'active' : ''}
                    onClick={() => setTierFilter('official')}
                  >
                    {t('settings:skills.marketplace.filterOfficial')}
                  </button>
                  <button
                    type="button"
                    className={tierFilter === 'community' ? 'active' : ''}
                    onClick={() => setTierFilter('community')}
                  >
                    {t('settings:skills.marketplace.filterCommunity')}
                  </button>
                </Segmented>
              )}

              <button
                type="button"
                className="btn small"
                disabled={marketplaceRefreshing}
                onClick={() =>
                  void useApp
                    .getState()
                    .loadMarketplace({ forceRefresh: true })
                    .catch((e) => useApp.getState().setError(e))
                }
              >
                <RefreshCw size={12} className={marketplaceRefreshing ? 'spin' : ''} />
                {marketplaceRefreshing
                  ? t('settings:skills.marketplace.refreshing')
                  : t('settings:skills.marketplace.refreshBtn')}
              </button>
            </div>

            {availableTags.length > 0 && (
              <div className="mp-tags-bar">
                <button
                  type="button"
                  className={`mp-tag-pill ${tagFilter === null ? 'active' : ''}`.trim()}
                  onClick={() => setTagFilter(null)}
                >
                  {t('settings:skills.marketplace.allTags')}
                </button>
                {availableTags.map((tag) => (
                  <button
                    key={tag}
                    type="button"
                    className={`mp-tag-pill ${tagFilter === tag ? 'active' : ''}`.trim()}
                    onClick={() => setTagFilter((prev) => (prev === tag ? null : tag))}
                  >
                    {translateMarketplaceTag(tag)}
                  </button>
                ))}
              </div>
            )}

            {(marketplaceLoading && !marketplaceCatalog) ||
            (marketplaceRefreshing && marketplaceItems.length === 0) ? (
              <div className="side-empty side-loading">
                <span className="spinner sm" />
                {t('settings:skills.marketplace.loading')}
              </div>
            ) : marketplaceItems.length === 0 ? (
              <div className="mp-empty">{t('settings:skills.marketplace.emptyCatalog')}</div>
            ) : filteredMarketplaceItems.length === 0 ? (
              <div className="mp-empty">
                <span>{t('settings:skills.marketplace.emptyFiltered')}</span>
                {hasActiveMarketplaceFilter && (
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => {
                      setSearchQuery('');
                      setTierFilter('all');
                      setTagFilter(null);
                    }}
                  >
                    {t('settings:skills.marketplace.resetFilters')}
                  </button>
                )}
              </div>
            ) : (
              <div className="mp-list">
                {filteredMarketplaceItems.map((item) => (
                  <MarketplaceSkillCard
                    key={item.id}
                    item={item}
                    installed={findInstalledMarketplaceSkill(skills, item)}
                    installing={Boolean(installingCatalogIds[item.id])}
                    hasGit={hasGit}
                    appVersion={capabilities?.version}
                    onInstall={handleInstallMarketplaceItem}
                    onManage={handleManageInstalled}
                    onSelectTag={(tag) => setTagFilter((prev) => (prev === tag ? null : tag))}
                  />
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      {activeEditor && activeEditor.kind !== 'none' && (
        <div
          ref={editorLayerRef}
          className={`settings-application skills-page skill-editor-layer ${editorAsOverlay ? 'is-overlay' : ''}`}
          inert={phase === 'closing'}
          style={
            editorAsOverlay
              ? {
                  top: overlayGeom.top,
                  ...(overlayGeom.minHeight > 0 ? { minHeight: overlayGeom.minHeight } : {}),
                }
              : undefined
          }
        >
          {renderEditorContent(activeEditor)}
        </div>
      )}
    </div>
  );
}
