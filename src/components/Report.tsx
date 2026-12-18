import {
  createContext,
  isValidElement,
  memo,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import DOMPurify from 'dompurify';
import {
  AlertTriangle,
  Check,
  ChevronRight,
  Copy,
  Files,
  Maximize2,
  RotateCcw,
  Sparkles,
  Users,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react';
import {
  DIAGRAM_MAX_SOURCE_LENGTH,
  DIAGRAM_MAX_ZOOM,
  DIAGRAM_MIN_ZOOM,
  DIAGRAM_ZOOM_STEP,
  centeredCamera,
  clampDiagramZoom,
  computeFitScale,
  computeInlineHeight,
  computeViewBox,
  formatViewBox,
  panCameraBy,
  parseSvgViewBox,
  prepareStreamingMarkdown,
  prepareVectorSvgMarkup,
  repairMermaidSyntax,
  sanitizeMermaidSource,
  zoomCameraAt,
  type DiagramCamera,
  type SvgBox,
  type ViewportSize,
} from '../diagram';
import { call, dateTime, useApp } from '../state';
import { useModalDialog } from '../dialog';
import { reportToolCalls, reportUsage } from '../usage';
import {
  formatDuration,
  isCodebaseReport,
  isCommitReport,
  isRangeReport,
  isWorkingTreeReport,
  reportDurationMs,
  reportFileStats,
  reportFileTarget,
  reportReadFiles,
  reportSeverityCounts,
  reportSkillName,
  reportSubagentCount,
  reportTargetMeta,
  reportThinkingMode,
  reportTitle,
} from '../workbench';
import { isThinkingActiveMode, thinkingModeLabelKey } from '../../shared/models';
import type {
  PreviewTarget,
  Report as ReportData,
  ReportOrchestrationMeta,
  ThinkingMode,
} from '../../shared/types';
import { Collapsible } from './Collapsible';
import { ScrollArea } from './ScrollArea';
import { TokenUsagePill } from './TokenUsagePill';

let rendering = Promise.resolve();
let diagramRenderSeq = 0;
const DIAGRAM_SVG_CACHE_LIMIT = 40;
const diagramSvgCache = new Map<string, string>();
const diagramRepairCache = new Map<string, string>();
const InsideMarkdownLink = createContext(false);

function cacheDiagramSvg(key: string, svg: string) {
  if (diagramSvgCache.has(key)) diagramSvgCache.delete(key);
  diagramSvgCache.set(key, svg);
  if (diagramSvgCache.size > DIAGRAM_SVG_CACHE_LIMIT) {
    const oldest = diagramSvgCache.keys().next().value;
    if (oldest !== undefined) diagramSvgCache.delete(oldest);
  }
}

function cacheDiagramRepair(originalSource: string, repairedSource: string) {
  if (diagramRepairCache.has(originalSource)) diagramRepairCache.delete(originalSource);
  diagramRepairCache.set(originalSource, repairedSource);
  if (diagramRepairCache.size > DIAGRAM_SVG_CACHE_LIMIT) {
    const oldest = diagramRepairCache.keys().next().value;
    if (oldest !== undefined) diagramRepairCache.delete(oldest);
  }
}

function DiagramLoading({ streaming = false }: { streaming?: boolean }) {
  const { t } = useTranslation('workbench');
  return (
    <div className="diagram diagram-loading" role="status" aria-live="polite">
      <div className="diagram-loading-inner">
        <div className="diagram-loading-head">
          <span className="spinner sm" />
          <span>{streaming ? t('report.diagramStreaming') : t('report.diagramRendering')}</span>
        </div>
        <div className="diagram-loading-skeleton" aria-hidden="true">
          <span className="sk-node" />
          <span className="sk-arrow" />
          <span className="sk-node wide" />
          <span className="sk-arrow" />
          <span className="sk-node" />
        </div>
      </div>
    </div>
  );
}

interface DiagramViewportProps {
  preparedSvg: string;
  baseBox: SvgBox;
  fullscreen: boolean;
  onRequestFullscreen?: () => void;
  onCloseFullscreen?: () => void;
}

/**
 * 矢量流程图交互画布：
 * - 直接通过 SVG viewBox 驱动缩放与平移，任意倍率保持矢量文字与线条像素级锐利；
 * - 仅在 SVG 内容变化时写入一次 DOM，缩放/拖拽/父组件刷新绝不 remount <svg>；
 * - 内联态不劫持普通鼠标滚轮（避免阻断长报告滚动），支持 Ctrl/⌘+滚轮（含捏合）、拖拽和双击全屏；
 * - 全屏灯箱态支持直接滚轮光标锚点缩放、拖拽平移、双击放大/重置与 +/-/0/Esc 快捷键。
 */
function DiagramViewport({
  preparedSvg,
  baseBox,
  fullscreen,
  onRequestFullscreen,
  onCloseFullscreen,
}: DiagramViewportProps) {
  const { t } = useTranslation('workbench');
  const stageRef = useRef<HTMLDivElement>(null);
  const hostRef = useRef<HTMLDivElement>(null);
  const svgElRef = useRef<SVGSVGElement | null>(null);
  const [viewport, setViewport] = useState<ViewportSize>(() =>
    fullscreen
      ? { w: Math.max(640, window.innerWidth - 64), h: Math.max(420, window.innerHeight - 64) }
      : { w: 720, h: computeInlineHeight(baseBox, 720) },
  );
  const [camera, setCamera] = useState<DiagramCamera>(() => centeredCamera(baseBox));
  const [dragging, setDragging] = useState(false);

  const dragRef = useRef<{ pointerId: number; lastX: number; lastY: number } | null>(null);
  const cameraRef = useRef(camera);
  cameraRef.current = camera;

  const padding = fullscreen ? 48 : 22;
  const maxFitScale = fullscreen ? 2.2 : 1.15;
  const fitScale = useMemo(
    () => computeFitScale(baseBox, viewport, padding, maxFitScale),
    [baseBox, viewport, padding, maxFitScale],
  );
  const fitScaleRef = useRef(fitScale);
  fitScaleRef.current = fitScale;

  const inlineHeight = useMemo(
    () => (fullscreen ? undefined : computeInlineHeight(baseBox, viewport.w)),
    [fullscreen, baseBox, viewport.w],
  );

  const appliedSvgRef = useRef<string | null>(null);
  // 仅当净化后的 SVG 文本变化时写入 DOM，并重置相机到居中适配态（React Activity 切回显隐时保留缩放与平移状态）。
  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    if (appliedSvgRef.current === preparedSvg && svgElRef.current?.isConnected) return;
    appliedSvgRef.current = preparedSvg;
    host.innerHTML = preparedSvg;
    svgElRef.current = host.querySelector('svg');
    const resetCam = centeredCamera(baseBox);
    cameraRef.current = resetCam;
    setCamera(resetCam);
  }, [preparedSvg, baseBox]);

  // 监听画布容器尺寸变化（窗口缩放、侧栏拖拽、全屏展开）。
  useLayoutEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const measure = () => {
      const rect = stage.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        setViewport((prev) =>
          Math.abs(prev.w - rect.width) < 1 && Math.abs(prev.h - rect.height) < 1
            ? prev
            : { w: rect.width, h: rect.height },
        );
      }
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(stage);
    return () => observer.disconnect();
  }, [fullscreen, inlineHeight]);

  // 同步写入 SVG viewBox，不触发 React 重建 SVG 节点。
  useLayoutEffect(() => {
    const svg = svgElRef.current;
    if (!svg) return;
    const vb = computeViewBox(viewport, fitScale, camera);
    svg.setAttribute('viewBox', formatViewBox(vb));
  }, [viewport, fitScale, camera, preparedSvg]);

  const resetView = useCallback(() => {
    const next = centeredCamera(baseBox);
    cameraRef.current = next;
    setCamera(next);
  }, [baseBox]);

  const zoomByFactor = useCallback((factor: number, offsetX = 0, offsetY = 0) => {
    setCamera((prev) => {
      const next = zoomCameraAt(
        prev,
        clampDiagramZoom(prev.zoom * factor),
        offsetX,
        offsetY,
        fitScaleRef.current,
      );
      cameraRef.current = next;
      return next;
    });
  }, []);

  // 使用 passive: false 的原生 wheel 监听，支持光标锚点缩放且不阻塞内联正文滚轮。
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (event: WheelEvent) => {
      if (!fullscreen && !event.ctrlKey && !event.metaKey) return;
      event.preventDefault();
      const rect = stage.getBoundingClientRect();
      const offsetX = event.clientX - (rect.left + rect.width / 2);
      const offsetY = event.clientY - (rect.top + rect.height / 2);
      const sensitivity = event.ctrlKey ? 0.0085 : 0.0022;
      const clampedDelta = Math.max(-180, Math.min(180, event.deltaY));
      const factor = Math.exp(-clampedDelta * sensitivity);
      zoomByFactor(factor, offsetX, offsetY);
    };
    stage.addEventListener('wheel', onWheel, { passive: false });
    return () => stage.removeEventListener('wheel', onWheel);
  }, [fullscreen, zoomByFactor]);

  // 全屏灯箱支持快捷键：+ / - 缩放、0 重置适配（跳过输入类控件）。
  useEffect(() => {
    if (!fullscreen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === 'INPUT' ||
          target.tagName === 'TEXTAREA' ||
          target.tagName === 'SELECT' ||
          target.isContentEditable)
      ) {
        return;
      }
      if (event.key === '+' || event.key === '=') {
        event.preventDefault();
        zoomByFactor(DIAGRAM_ZOOM_STEP);
      } else if (event.key === '-' || event.key === '_') {
        event.preventDefault();
        zoomByFactor(1 / DIAGRAM_ZOOM_STEP);
      } else if (event.key === '0') {
        event.preventDefault();
        resetView();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [fullscreen, zoomByFactor, resetView]);

  const handlePointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    dragRef.current = { pointerId: event.pointerId, lastX: event.clientX, lastY: event.clientY };
    setDragging(true);
  };

  const handlePointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    const dx = event.clientX - drag.lastX;
    const dy = event.clientY - drag.lastY;
    if (dx === 0 && dy === 0) return;
    drag.lastX = event.clientX;
    drag.lastY = event.clientY;
    setCamera((prev) => {
      const next = panCameraBy(prev, dx, dy, fitScaleRef.current);
      cameraRef.current = next;
      return next;
    });
  };

  const endDrag = (event: React.PointerEvent<HTMLDivElement>) => {
    if (dragRef.current?.pointerId !== event.pointerId) return;
    dragRef.current = null;
    setDragging(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  };

  const handleDoubleClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (!fullscreen) {
      onRequestFullscreen?.();
      return;
    }
    const stage = stageRef.current;
    if (!stage) return;
    if (Math.abs(cameraRef.current.zoom - 1) < 0.08) {
      const rect = stage.getBoundingClientRect();
      const offsetX = event.clientX - (rect.left + rect.width / 2);
      const offsetY = event.clientY - (rect.top + rect.height / 2);
      zoomByFactor(1.8, offsetX, offsetY);
    } else {
      resetView();
    }
  };

  const percent = Math.round(camera.zoom * 100);
  const canZoomOut = camera.zoom > DIAGRAM_MIN_ZOOM + 0.001;
  const canZoomIn = camera.zoom < DIAGRAM_MAX_ZOOM - 0.001;
  const isDefaultView =
    Math.abs(camera.zoom - 1) < 0.005 &&
    Math.abs(camera.cx - (baseBox.x + baseBox.w / 2)) < 0.5 &&
    Math.abs(camera.cy - (baseBox.y + baseBox.h / 2)) < 0.5;

  return (
    <div className={`diagram-viewport ${fullscreen ? 'is-fullscreen' : 'is-inline'}`}>
      <div
        ref={stageRef}
        className={`diagram-stage ${dragging ? 'is-dragging' : ''}`}
        style={inlineHeight ? { height: inlineHeight } : undefined}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onDoubleClick={handleDoubleClick}
      >
        <div ref={hostRef} className="diagram-svg-host" />
      </div>

      {fullscreen && onCloseFullscreen && (
        <button
          type="button"
          className="diagram-close-btn"
          title={t('report.diagramExitFullscreen')}
          aria-label={t('report.diagramExitFullscreenAria')}
          onClick={onCloseFullscreen}
        >
          <X size={16} />
        </button>
      )}

      <div
        className={`diagram-toolbar ${fullscreen ? 'floating' : 'inline'}`}
        role="toolbar"
        aria-label={t('report.diagramControlsAria')}
        onPointerDown={(event) => event.stopPropagation()}
        onDoubleClick={(event) => event.stopPropagation()}
      >
        <button
          type="button"
          className="diagram-tool-btn"
          title={fullscreen ? t('report.diagramZoomOutKey') : t('report.diagramZoomOut')}
          aria-label={t('report.diagramZoomOutAria')}
          disabled={!canZoomOut}
          onClick={() => zoomByFactor(1 / DIAGRAM_ZOOM_STEP)}
        >
          <ZoomOut size={13} />
        </button>
        <button
          type="button"
          className="diagram-zoom-readout tabular"
          title={fullscreen ? t('report.diagramResetFit') : t('report.diagramResetView')}
          aria-label={t('report.diagramResetAria')}
          disabled={isDefaultView}
          onClick={resetView}
        >
          {percent}%
        </button>
        <button
          type="button"
          className="diagram-tool-btn"
          title={fullscreen ? t('report.diagramZoomInKey') : t('report.diagramZoomIn')}
          aria-label={t('report.diagramZoomInAria')}
          disabled={!canZoomIn}
          onClick={() => zoomByFactor(DIAGRAM_ZOOM_STEP)}
        >
          <ZoomIn size={13} />
        </button>
        {fullscreen ? (
          <>
            <span className="diagram-tool-sep" />
            <button
              type="button"
              className="diagram-tool-btn"
              title={t('report.diagramFitWindow')}
              aria-label={t('report.diagramFitWindowAria')}
              disabled={isDefaultView}
              onClick={resetView}
            >
              <RotateCcw size={13} />
            </button>
          </>
        ) : (
          onRequestFullscreen && (
            <>
              <span className="diagram-tool-sep" />
              <button
                type="button"
                className="diagram-tool-btn"
                title={t('report.diagramFullscreen')}
                aria-label={t('report.diagramFullscreen')}
                onClick={onRequestFullscreen}
              >
                <Maximize2 size={13} />
              </button>
            </>
          )
        )}
      </div>

      {fullscreen && <div className="diagram-lightbox-hint">{t('report.diagramFullscreenHint')}</div>}
    </div>
  );
}

function DiagramLightbox({
  preparedSvg,
  baseBox,
  sourceRect,
  sourceRef,
  onClose,
}: {
  preparedSvg: string;
  baseBox: SvgBox;
  sourceRect: {
    left: number;
    top: number;
    right: number;
    bottom: number;
    width: number;
    height: number;
  } | null;
  sourceRef: React.RefObject<HTMLDivElement | null>;
  onClose: () => void;
}) {
  const { t } = useTranslation('workbench');
  const ref = useRef<HTMLDialogElement>(null);
  const { requestClose } = useModalDialog(ref, {
    initialFocusSelector: '.diagram-close-btn',
    sourceRect,
    sourceRef,
    dimSource: true,
    contentSelector: '.diagram-toolbar.floating, .diagram-close-btn, .diagram-lightbox-hint',
    enterDuration: 330,
    exitDuration: 270,
  });
  const handleClose = () => requestClose(onClose);

  return createPortal(
    <dialog
      ref={ref}
      tabIndex={-1}
      className="diagram-lightbox"
      aria-label={t('report.diagramFullscreenAria')}
      onCancel={(event) => {
        event.preventDefault();
        handleClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) handleClose();
      }}
    >
      <DiagramViewport
        preparedSvg={preparedSvg}
        baseBox={baseBox}
        fullscreen
        onCloseFullscreen={handleClose}
      />
    </dialog>,
    document.body,
  );
}

function enqueueMermaidRender<T>(task: () => Promise<T>): Promise<T> {
  const next = rendering.catch(() => {}).then(task);
  rendering = next.then(
    () => {},
    () => {},
  );
  return next;
}

function getMermaidThemeVariables(theme: 'dark' | 'light', accent: string) {
  if (accent === 'pixel-lemon') {
    return theme === 'dark'
      ? {
          darkMode: true,
          background: '#18181d',
          primaryColor: '#202026',
          primaryBorderColor: '#ffd43b',
          primaryTextColor: '#f5f2e8',
          secondaryColor: '#292931',
          secondaryBorderColor: '#989386',
          secondaryTextColor: '#f5f2e8',
          tertiaryColor: '#18181d',
          tertiaryBorderColor: '#6f6b61',
          tertiaryTextColor: '#c6c1b4',
          lineColor: '#ffd43b',
          textColor: '#f5f2e8',
          mainBkg: '#202026',
          nodeBorder: '#ffd43b',
          clusterBkg: '#141417',
          clusterBorder: '#6f6b61',
          edgeLabelBackground: '#18181d',
          fontSize: '12px',
        }
      : {
          darkMode: false,
          background: '#f6f2e6',
          primaryColor: '#ffffff',
          primaryBorderColor: '#141416',
          primaryTextColor: '#141416',
          secondaryColor: '#fff9db',
          secondaryBorderColor: '#141416',
          secondaryTextColor: '#141416',
          tertiaryColor: '#f3eee0',
          tertiaryBorderColor: '#3b3a3f',
          tertiaryTextColor: '#3b3a3f',
          lineColor: '#141416',
          textColor: '#141416',
          mainBkg: '#ffffff',
          nodeBorder: '#141416',
          clusterBkg: '#f3eee0',
          clusterBorder: '#141416',
          edgeLabelBackground: '#faf7ee',
          fontSize: '12px',
        };
  }
  if (accent === 'macaron' && theme === 'light') {
    return {
      darkMode: false,
      background: '#f8f2f9',
      primaryColor: '#ffffff',
      primaryBorderColor: '#e0cbd9',
      primaryTextColor: '#2d2230',
      secondaryColor: '#fbf1f5',
      secondaryBorderColor: '#e0cbd9',
      secondaryTextColor: '#2d2230',
      tertiaryColor: '#f8f2f9',
      tertiaryBorderColor: '#eadbe5',
      tertiaryTextColor: '#5c4b61',
      lineColor: '#c44d7a',
      textColor: '#2d2230',
      mainBkg: '#ffffff',
      nodeBorder: '#e0cbd9',
      clusterBkg: '#f5eef8',
      clusterBorder: '#e0cbd9',
      edgeLabelBackground: '#f8f2f9',
      fontSize: '12px',
    };
  }
  return theme === 'dark'
    ? {
        darkMode: true,
        background: '#252526',
        primaryColor: '#2d2d30',
        primaryBorderColor: '#4a4a52',
        primaryTextColor: '#dcdcdc',
        secondaryColor: '#323236',
        secondaryBorderColor: '#4a4a52',
        secondaryTextColor: '#dcdcdc',
        tertiaryColor: '#252526',
        tertiaryBorderColor: '#3b3b40',
        tertiaryTextColor: '#b2b2b6',
        lineColor:
          accent === 'macaron'
            ? '#f69ec0'
            : accent === 'cobalt'
              ? '#7aa4f8'
              : accent === 'copper'
                ? '#f0945a'
                : '#5cd3fa',
        textColor: '#dcdcdc',
        mainBkg: '#2d2d30',
        nodeBorder: '#4a4a52',
        clusterBkg: '#1e1e1e',
        clusterBorder: '#3b3b40',
        edgeLabelBackground: '#252526',
        fontSize: '12px',
      }
    : {
        darkMode: false,
        background: '#f8f9fb',
        primaryColor: '#ffffff',
        primaryBorderColor: '#cbd5e1',
        primaryTextColor: '#111622',
        secondaryColor: '#f4f5f7',
        secondaryBorderColor: '#cbd5e1',
        secondaryTextColor: '#111622',
        tertiaryColor: '#f8f9fb',
        tertiaryBorderColor: '#dbe2ec',
        tertiaryTextColor: '#4a5365',
        lineColor: accent === 'cobalt' ? '#2563eb' : accent === 'copper' ? '#c2511a' : '#0284c7',
        textColor: '#111622',
        mainBkg: '#ffffff',
        nodeBorder: '#cbd5e1',
        clusterBkg: '#eef1f6',
        clusterBorder: '#cbd5e1',
        edgeLabelBackground: '#f8f9fb',
        fontSize: '12px',
      };
}

async function renderMermaidToSafeSvg(
  safeSource: string,
  theme: 'dark' | 'light',
  accent: string,
  isActive?: () => boolean,
): Promise<{ svg: string; resolvedSource: string } | null> {
  return enqueueMermaidRender(async () => {
    if (isActive && !isActive()) return null;
    const { default: mermaid } = await import('mermaid');
    if (isActive && !isActive()) return null;
    const themeVariables = getMermaidThemeVariables(theme, accent);
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      htmlLabels: false,
      theme: 'base',
      themeVariables,
      maxTextSize: DIAGRAM_MAX_SOURCE_LENGTH,
      maxEdges: 150,
      flowchart: { htmlLabels: false, curve: 'basis' },
      suppressErrorRendering: true,
    });
    const renderOnce = async (code: string) => {
      const renderId = `collate-diagram-${++diagramRenderSeq}`;
      try {
        return await mermaid.render(renderId, code);
      } finally {
        document.getElementById(`d${renderId}`)?.remove();
      }
    };
    let rendered;
    let resolvedSource = safeSource;
    try {
      rendered = await renderOnce(safeSource);
    } catch (firstErr) {
      const repaired = repairMermaidSyntax(safeSource);
      if (!repaired) throw firstErr;
      rendered = await renderOnce(repaired);
      resolvedSource = repaired;
    }
    const clean = DOMPurify.sanitize(rendered.svg, {
      USE_PROFILES: { svg: true, svgFilters: true },
      FORBID_TAGS: ['a', 'image', 'foreignObject', 'script'],
      FORBID_ATTR: ['href', 'xlink:href', 'onload', 'onclick'],
    });
    if (!clean.includes('<svg')) {
      throw new Error('Rendered SVG is empty');
    }
    return { svg: clean, resolvedSource };
  });
}

const Diagram = memo(function Diagram({ source }: { source: string }) {
  const { t } = useTranslation('workbench');
  const theme = useApp((s) => s.theme);
  const accent = useApp((s) => s.accent);
  const profileId = useApp((s) => s.profileId);
  const selectedModel = useApp((s) => s.selectedModel);
  const setError = useApp((s) => s.setError);
  const notify = useApp((s) => s.notify);
  const [repairedState, setRepairedState] = useState<{ source: string; repaired: string | null }>(() => ({
    source,
    repaired: diagramRepairCache.get(source) ?? null,
  }));
  const [repairing, setRepairing] = useState(false);
  const [syntaxErrorDetail, setSyntaxErrorDetail] = useState('');
  const repairSeqRef = useRef(0);
  const repairedSource =
    repairedState.source === source ? repairedState.repaired : (diagramRepairCache.get(source) ?? null);
  const activeSource = repairedSource ?? source;
  const sanitizedActive = useMemo(() => sanitizeMermaidSource(activeSource), [activeSource]);
  const cacheKey = `${theme}:${accent}:${activeSource}`;
  const cachedSvg = diagramSvgCache.get(cacheKey) ?? '';
  const [renderedSvg, setRenderedSvg] = useState<{ key: string; svg: string } | null>(() =>
    cachedSvg ? { key: cacheKey, svg: cachedSvg } : null,
  );
  const svg = cachedSvg || (renderedSvg?.key === cacheKey ? renderedSvg.svg : '');
  const [errorState, setErrorState] = useState<{
    key: string;
    reason: 'unsafe' | 'too_large' | 'empty' | 'syntax';
  } | null>(null);
  const errorReason = errorState?.key === cacheKey ? errorState.reason : null;
  const [fullscreen, setFullscreen] = useState(false);
  const diagramRef = useRef<HTMLDivElement>(null);
  const [sourceRect, setSourceRect] = useState<{
    left: number;
    top: number;
    right: number;
    bottom: number;
    width: number;
    height: number;
  } | null>(null);
  useEffect(() => {
    repairSeqRef.current += 1;
    setRepairedState({ source, repaired: diagramRepairCache.get(source) ?? null });
    setRepairing(false);
    return () => {
      repairSeqRef.current += 1;
    };
  }, [source]);
  useEffect(() => {
    let alive = true;
    const cached = diagramSvgCache.get(cacheKey);
    if (cached) {
      setRenderedSvg((prev) =>
        prev?.key === cacheKey && prev.svg === cached ? prev : { key: cacheKey, svg: cached },
      );
      setErrorState(null);
      setSyntaxErrorDetail('');
      return;
    }
    setErrorState(null);
    setSyntaxErrorDetail('');
    setFullscreen(false);
    if (!sanitizedActive.ok) {
      setErrorState({ key: cacheKey, reason: sanitizedActive.reason });
      return;
    }
    void renderMermaidToSafeSvg(sanitizedActive.source, theme, accent, () => alive)
      .then((rendered) => {
        if (!alive || !rendered) return;
        cacheDiagramSvg(cacheKey, rendered.svg);
        setRenderedSvg({ key: cacheKey, svg: rendered.svg });
      })
      .catch((err) => {
        if (alive) {
          const detail = err instanceof Error ? err.message : String(err ?? '');
          setSyntaxErrorDetail(detail.slice(0, 1200));
          setErrorState({ key: cacheKey, reason: 'syntax' });
        }
      });
    return () => {
      alive = false;
    };
  }, [sanitizedActive, cacheKey, theme, accent]);

  const handleAiRepair = useCallback(async () => {
    if (!profileId || repairing || !sanitizedActive.ok) return;
    const seq = ++repairSeqRef.current;
    setRepairing(true);
    try {
      const result = await call(
        window.collate.diagrams.repair({
          profileId,
          ...(selectedModel ? { model: selectedModel } : {}),
          source: sanitizedActive.source,
          ...(syntaxErrorDetail ? { error: syntaxErrorDetail } : {}),
        }),
      );
      if (seq !== repairSeqRef.current) return;
      const checked = sanitizeMermaidSource(result.source);
      if (!checked.ok) {
        notify('warning', t('report.diagramRepairFailedUnsafe'));
        return;
      }
      let probed: { svg: string; resolvedSource: string } | null;
      try {
        probed = await renderMermaidToSafeSvg(
          checked.source,
          theme,
          accent,
          () => seq === repairSeqRef.current,
        );
      } catch {
        if (seq === repairSeqRef.current) notify('warning', t('report.diagramRepairFailedRender'));
        return;
      }
      if (!probed || seq !== repairSeqRef.current) return;
      cacheDiagramSvg(`${theme}:${accent}:${probed.resolvedSource}`, probed.svg);
      cacheDiagramRepair(source, probed.resolvedSource);
      setRepairedState({ source, repaired: probed.resolvedSource });
    } catch (error) {
      if (seq === repairSeqRef.current) setError(error);
    } finally {
      if (seq === repairSeqRef.current) setRepairing(false);
    }
  }, [
    profileId,
    selectedModel,
    repairing,
    sanitizedActive,
    syntaxErrorDetail,
    source,
    theme,
    accent,
    notify,
    setError,
    t,
  ]);

  const handleCopySource = useCallback(() => {
    void call(window.collate.app.copy({ text: activeSource }))
      .then(() => notify('success', t('report.diagramCopiedToast')))
      .catch(setError);
  }, [activeSource, notify, setError, t]);

  const parsed = useMemo(() => {
    if (!svg) return null;
    const baseBox = parseSvgViewBox(svg);
    if (!baseBox) return null;
    return { baseBox, preparedSvg: prepareVectorSvgMarkup(svg) };
  }, [svg]);

  if (errorReason)
    return (
      <div className="diagram-fallback">
        <div className="diagram-fallback-head">
          <span className="diagram-fallback-title">
            <AlertTriangle size={13} />
            <span>
              {errorReason === 'syntax' || errorReason === 'empty'
                ? t('report.diagramSyntaxFallback')
                : t('report.diagramFallback')}
            </span>
          </span>
          <div className="diagram-fallback-actions">
            {errorReason === 'syntax' && (
              <button
                type="button"
                className="tool-chip ai"
                disabled={repairing || !profileId}
                title={!profileId ? t('report.diagramRepairNoProvider') : t('report.diagramRepairBtn')}
                onClick={() => void handleAiRepair()}
              >
                {repairing ? <span className="mini-spinner" /> : <Sparkles size={12} />}
                <span>{repairing ? t('report.diagramRepairing') : t('report.diagramRepairBtn')}</span>
              </button>
            )}
            <button
              type="button"
              className="tool-chip"
              title={t('report.diagramCopySource')}
              onClick={handleCopySource}
            >
              <Copy size={12} />
              <span>{t('report.diagramCopySource')}</span>
            </button>
          </div>
        </div>
        <pre>{activeSource}</pre>
      </div>
    );
  if (!svg) return <DiagramLoading />;
  if (!parsed) return <div className="diagram" dangerouslySetInnerHTML={{ __html: svg }} />;

  return (
    <div className="diagram" ref={diagramRef}>
      <DiagramViewport
        preparedSvg={parsed.preparedSvg}
        baseBox={parsed.baseBox}
        fullscreen={false}
        onRequestFullscreen={() => {
          const r = diagramRef.current?.getBoundingClientRect();
          setSourceRect(
            r
              ? {
                  left: r.left,
                  top: r.top,
                  right: r.right,
                  bottom: r.bottom,
                  width: r.width,
                  height: r.height,
                }
              : null,
          );
          setFullscreen(true);
        }}
      />
      {fullscreen && (
        <DiagramLightbox
          preparedSvg={parsed.preparedSvg}
          baseBox={parsed.baseBox}
          sourceRect={sourceRect}
          sourceRef={diagramRef}
          onClose={() => setFullscreen(false)}
        />
      )}
    </div>
  );
});
/**
 * 从被点击的报告文件链接周边 DOM 提取代码锚点候选片段（行内 code 与紧邻代码块行），
 * 用于工作区文件发生行偏移时的轻量级自动重定位。
 */
function extractContextAnchors(el: HTMLElement | null): string[] {
  if (!el) return [];
  const candidates: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string) => {
    const cleaned = raw.replace(/\s+/g, ' ').trim();
    if (cleaned.length < 4 || cleaned.length > 180) return;
    if (!/[a-zA-Z0-9_\u4e00-\u9fa5]{3,}/.test(cleaned)) return;
    // 排除纯路径+行号形式，避免拿文件名本身去正文里乱匹配
    if (/^[./\\a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9]+)?(?:#L\d+(?:-L?\d+)?|:\d+(?::\d+)?(?:-\d+)?)?$/.test(cleaned)) {
      if (cleaned.includes('/') || cleaned.includes('\\') || /(?:#L|:\d+)/.test(cleaned)) return;
    }
    if (seen.has(cleaned)) return;
    seen.add(cleaned);
    candidates.push(cleaned);
  };

  const collectFromRoot = (root: Element) => {
    for (const pre of root.querySelectorAll('pre')) {
      const text = pre.textContent ?? '';
      for (const line of text.split(/\r?\n/)) {
        if (candidates.length >= 6) return;
        push(line);
      }
    }
    for (const code of root.querySelectorAll('code')) {
      if (candidates.length >= 6) return;
      if (code.closest('pre')) continue;
      if (el.contains(code) || code.contains(el)) continue;
      if (code.closest('.inline-link, .report-file-link')) continue;
      push(code.textContent ?? '');
    }
  };

  const heading = el.closest('h1, h2, h3, h4, h5, h6');
  if (heading) {
    let sibling = heading.nextElementSibling;
    for (let step = 0; step < 2 && sibling && candidates.length < 6; step++) {
      if (/^H[1-6]$/.test(sibling.tagName)) break;
      // 跳过已包含其它文件链接的块，减少同一小节多文件混排时的串锚点
      if (sibling.querySelector('.report-file-link, .inline-link')) break;
      collectFromRoot(sibling);
      sibling = sibling.nextElementSibling;
    }
    return candidates;
  }

  const container = el.closest('li, tr, p, blockquote');
  if (container) {
    collectFromRoot(container);
    // 仅当当前段落未采到任何锚点且不含其他文件链接时，才顺带读取紧邻的下一个代码块
    if (
      candidates.length === 0 &&
      container.tagName === 'P' &&
      container.nextElementSibling?.tagName === 'PRE' &&
      container.querySelectorAll('.report-file-link, .inline-link').length <= 1
    ) {
      collectFromRoot(container.nextElementSibling);
    }
  }
  return candidates;
}

export function Markdown({
  text,
  streaming = false,
  resolveFile,
  open,
}: {
  text: string;
  streaming?: boolean;
  resolveFile?: (reference: string, anchors?: string[]) => PreviewTarget | undefined;
  open?: (target: PreviewTarget) => void;
}) {
  const { t } = useTranslation('workbench');
  const prepared = useMemo(
    () => (streaming ? prepareStreamingMarkdown(text) : { markdown: text, hasPendingMermaid: false }),
    [text, streaming],
  );
  const components = useMemo<Components>(
    () => ({
      img: ({ alt }) => (
        <span className="muted">
          {t('report.externalImageBlocked', { alt: alt ?? t('report.imageFallbackAlt') })}
        </span>
      ),
      a: ({ href, children }) => (
        <button
          className="inline-link"
          data-preview-trigger
          onClick={(event) => {
            const anchors = extractContextAnchors(event.currentTarget);
            const target = href && resolveFile?.(href, anchors);
            if (target) {
              open?.(target);
              return;
            }
            if (href && /^https?:\/\//i.test(href))
              void call(window.collate.app.openExternal({ url: href })).catch(useApp.getState().setError);
          }}
        >
          <InsideMarkdownLink.Provider value={true}>{children}</InsideMarkdownLink.Provider>
        </button>
      ),
      pre: ({ children, ...props }) => {
        if (
          isValidElement<{ className?: string }>(children) &&
          children.props?.className === 'language-mermaid'
        ) {
          return <>{children}</>;
        }
        return <pre {...props}>{children}</pre>;
      },
      code: function Code({ className, children, ...props }) {
        const insideLink = useContext(InsideMarkdownLink);
        const rawRef = String(children);
        return className === 'language-mermaid' ? (
          <Diagram source={rawRef.trim()} />
        ) : !insideLink && !className && resolveFile?.(rawRef) ? (
          <button
            className="inline-link report-file-link"
            data-preview-trigger
            onClick={(event) => {
              const anchors = extractContextAnchors(event.currentTarget);
              const target = resolveFile!(rawRef, anchors);
              if (target) open?.(target);
            }}
          >
            {children}
          </button>
        ) : (
          <code className={className} {...props}>
            {children}
          </code>
        );
      },
    }),
    [resolveFile, open, t],
  );
  return (
    <div className="markdown">
      {prepared.markdown && (
        <ReactMarkdown remarkPlugins={[remarkGfm]} skipHtml components={components}>
          {prepared.markdown}
        </ReactMarkdown>
      )}
      {prepared.hasPendingMermaid && <DiagramLoading streaming />}
    </div>
  );
}
const MODEL_TIP_MARGIN = 8;
const MODEL_TIP_OFFSET = 6;
const MODEL_TIP_EST_WIDTH = 248;

function clampModelTipCoords(anchor: DOMRect, width: number, height: number): { left: number; top: number } {
  const left = Math.max(
    MODEL_TIP_MARGIN,
    Math.min(anchor.left, window.innerWidth - width - MODEL_TIP_MARGIN),
  );
  const fitsBelow = anchor.bottom + MODEL_TIP_OFFSET + height <= window.innerHeight - MODEL_TIP_MARGIN;
  const top =
    fitsBelow || anchor.top < height + MODEL_TIP_OFFSET + MODEL_TIP_MARGIN
      ? Math.min(
          anchor.bottom + MODEL_TIP_OFFSET,
          Math.max(MODEL_TIP_MARGIN, window.innerHeight - height - MODEL_TIP_MARGIN),
        )
      : Math.max(MODEL_TIP_MARGIN, anchor.top - height - MODEL_TIP_OFFSET);
  return { left, top };
}

/** 报告元信息中的模型标签：悬停或聚焦时展示当时生效的思考模式与强度快照（旧报告无记录时保持静默）。 */
function ModelMetaPill({ model, thinking }: { model: string; thinking: ThinkingMode | null }) {
  const { t } = useTranslation(['workbench', 'settings']);
  const tipId = useId();
  const triggerRef = useRef<HTMLSpanElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [coords, setCoords] = useState<{ left: number; top: number }>({
    left: MODEL_TIP_MARGIN,
    top: MODEL_TIP_MARGIN,
  });

  const show = useCallback((el: HTMLElement) => {
    const bounds = el.getBoundingClientRect();
    setCoords({
      left: Math.max(
        MODEL_TIP_MARGIN,
        Math.min(bounds.left, window.innerWidth - MODEL_TIP_EST_WIDTH - MODEL_TIP_MARGIN),
      ),
      top: bounds.bottom + MODEL_TIP_OFFSET,
    });
    setOpen(true);
  }, []);

  useLayoutEffect(() => {
    if (!open || !thinking) return;
    const node = tipRef.current;
    const trigger = triggerRef.current;
    if (!node || !trigger) return;
    if (typeof node.showPopover === 'function') {
      try {
        if (!node.matches(':popover-open')) node.showPopover();
      } catch {
        /* 退化为普通 fixed 定位 */
      }
    }
    const anchor = trigger.getBoundingClientRect();
    const box = node.getBoundingClientRect();
    if (box.width > 0 && box.height > 0) {
      setCoords(clampModelTipCoords(anchor, box.width, box.height));
    }
    return () => {
      if (typeof node.hidePopover === 'function') {
        try {
          if (node.matches(':popover-open')) node.hidePopover();
        } catch {
          /* 节点已断开或关闭 */
        }
      }
    };
  }, [open, thinking, model]);

  useEffect(() => {
    if (!open) return;
    const hide = () => setOpen(false);
    window.addEventListener('scroll', hide, true);
    window.addEventListener('resize', hide);
    return () => {
      window.removeEventListener('scroll', hide, true);
      window.removeEventListener('resize', hide);
    };
  }, [open]);

  if (!thinking) {
    return <span className="pill mono">{model}</span>;
  }

  const thinkingActive = isThinkingActiveMode(thinking);
  const thinkingLabel = t(thinkingModeLabelKey(thinking));

  return (
    <span
      ref={triggerRef}
      className={`pill mono model-meta-pill${open ? ' open' : ''}`}
      tabIndex={0}
      aria-describedby={open ? tipId : undefined}
      onMouseEnter={(event) => show(event.currentTarget)}
      onMouseLeave={(event) => {
        if (document.activeElement !== event.currentTarget) setOpen(false);
      }}
      onFocus={(event) => show(event.currentTarget)}
      onBlur={() => setOpen(false)}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && open) {
          event.preventDefault();
          event.stopPropagation();
          setOpen(false);
        }
      }}
    >
      {model}
      {open &&
        createPortal(
          <div
            ref={tipRef}
            id={tipId}
            role="tooltip"
            popover="manual"
            className="model-meta-pop"
            style={coords}
          >
            <div className="model-meta-pop-row">
              <span className="model-meta-pop-label">{t('workbench:report.modelTooltipModel')}</span>
              <span className="mono model-meta-pop-val">{model}</span>
            </div>
            <div className="model-meta-pop-row">
              <span className="model-meta-pop-label">{t('workbench:report.modelTooltipThinking')}</span>
              <span className={`model-meta-pop-val${thinkingActive ? ' accent' : ''}`}>{thinkingLabel}</span>
            </div>
          </div>,
          document.body,
        )}
    </span>
  );
}

function EvidenceDisclosure({
  summary,
  className,
  children,
}: {
  summary: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const bodyId = useId();
  return (
    <section className={className ? `snapshot-evidence ${className}` : 'snapshot-evidence'}>
      <button
        type="button"
        className="snapshot-evidence-toggle"
        aria-expanded={open}
        aria-controls={open ? bodyId : undefined}
        onClick={() => setOpen((v) => !v)}
      >
        <ChevronRight size={13} className={`chev-rot ${open ? 'open' : ''}`} />
        <span>{summary}</span>
      </button>
      <Collapsible open={open} id={bodyId}>
        {children}
      </Collapsible>
    </section>
  );
}

export const Report = memo(function Report({
  report,
  open,
}: {
  report: ReportData;
  open?: (target: PreviewTarget) => void;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const resolveFile = useCallback(
    (reference: string, anchors?: string[]) => reportFileTarget(report, reference, anchors),
    [report],
  );
  const commitMode = isCommitReport(report);
  const codebaseMode = isCodebaseReport(report);
  const workingTreeMode = isWorkingTreeReport(report);
  const rangeMode = isRangeReport(report);
  const targetMeta = reportTargetMeta(report);
  const severityCounts = useMemo(() => reportSeverityCounts(report), [report]);
  const triggerLabel = useMemo(() => {
    if (report.trigger === 'cli') return t('workbench:report.triggerCli');
    if (report.trigger === 'mcp') return t('workbench:report.triggerMcp');
    if (report.trigger === 'hook') return t('workbench:report.triggerHook');
    return '';
  }, [report.trigger, t]);
  const readFiles = useMemo(() => reportReadFiles(report), [report]);
  const fileStats = useMemo(() => reportFileStats(report), [report]);
  const totalFiles = fileStats.total;
  const skillName = useMemo(() => reportSkillName(report, t), [report, t]);
  const model = typeof report.metadata?.model === 'string' ? report.metadata.model : '';
  const thinking = useMemo(() => reportThinkingMode(report), [report]);
  const usage = useMemo(() => reportUsage(report), [report]);
  const toolCalls = useMemo(() => reportToolCalls(report), [report]);
  const durationMs = useMemo(() => reportDurationMs(report), [report]);
  const subagentCount = useMemo(() => reportSubagentCount(report), [report]);
  const orchestration = useMemo<ReportOrchestrationMeta | null>(() => {
    const raw = report.metadata?.orchestration;
    if (!raw || typeof raw !== 'object') return null;
    const rec = raw as Partial<ReportOrchestrationMeta>;
    if (rec.mode !== 'multi' || !Array.isArray(rec.lanes)) return null;
    return rec as ReportOrchestrationMeta;
  }, [report.metadata]);
  const stagedRepoTargets = useMemo(() => {
    if (commitMode || codebaseMode || rangeMode) return [];
    if (targetMeta?.items.length) {
      return targetMeta.items.map((item) => ({ key: item.repoId, name: item.repoName }));
    }
    return report.snapshots.map((s) => ({ key: s.id, name: s.repositoryDisplayName }));
  }, [commitMode, codebaseMode, rangeMode, targetMeta, report.snapshots]);
  return (
    <article className="report">
      <header className="report-heading">
        <h1>{reportTitle(report, t)}</h1>
        <time>{dateTime(report.createdAt)}</time>
      </header>
      <div className="report-meta">
        {commitMode && targetMeta
          ? targetMeta.items.map((item) => (
              <span
                className="pill accent mono"
                key={`${item.repoId}:${item.commitOid ?? ''}`}
                title={item.commitSubject ?? ''}
              >
                {item.commitOid ? `${item.repoName}@${item.commitOid.slice(0, 8)}` : item.repoName}
              </span>
            ))
          : codebaseMode && targetMeta
            ? targetMeta.items.map((item) => {
                const sourceLabel = item.source
                  ? t(
                      item.source === 'head'
                        ? 'workbench:report.sourceHead'
                        : 'workbench:report.sourceWorking',
                    )
                  : '';
                const tooltip = item.paths?.length
                  ? sourceLabel
                    ? t('workbench:report.repoSourceDirTooltip', {
                        repo: item.repoName,
                        source: sourceLabel,
                        paths: item.paths.join(', '),
                      })
                    : t('workbench:report.dirTooltip', {
                        repo: item.repoName,
                        paths: item.paths.join(', '),
                      })
                  : sourceLabel
                    ? t('workbench:report.repoSourceTooltip', {
                        repo: item.repoName,
                        source: sourceLabel,
                      })
                    : item.repoName;
                return (
                  <span className="pill accent" key={item.repoId} title={tooltip}>
                    {item.paths?.length
                      ? t('workbench:report.dirCount', { repo: item.repoName, count: item.paths.length })
                      : item.repoName}
                  </span>
                );
              })
            : rangeMode && targetMeta
              ? targetMeta.items.map((item) => (
                  <span
                    className="pill accent mono"
                    key={`${item.repoId}:${item.baseRef ?? ''}`}
                    title={item.mergeBaseOid ?? item.baseRef ?? ''}
                  >
                    {item.baseRef ? `${item.repoName} (${item.baseRef}..HEAD)` : item.repoName}
                  </span>
                ))
              : stagedRepoTargets.map((item) => (
                  <span className="pill accent" key={item.key}>
                    {item.name}
                  </span>
                ))}
        {workingTreeMode && <span className="pill">{t('workbench:report.scopeWorkingTree')}</span>}
        {triggerLabel && <span className="pill report-trigger-pill">{triggerLabel}</span>}
        {severityCounts && (
          <span className="severity-badge-group" aria-label={t('workbench:report.severitySummaryAria')}>
            <span
              className={`pill tabular sev-pill sev-critical${severityCounts.critical > 0 ? ' nonzero' : ''}`}
            >
              {t('workbench:report.severityCritical', { count: severityCounts.critical })}
            </span>
            <span className={`pill tabular sev-pill sev-high${severityCounts.high > 0 ? ' nonzero' : ''}`}>
              {t('workbench:report.severityHigh', { count: severityCounts.high })}
            </span>
            <span
              className={`pill tabular sev-pill sev-medium${severityCounts.medium > 0 ? ' nonzero' : ''}`}
            >
              {t('workbench:report.severityMedium', { count: severityCounts.medium })}
            </span>
            <span className={`pill tabular sev-pill sev-low${severityCounts.low > 0 ? ' nonzero' : ''}`}>
              {t('workbench:report.severityLow', { count: severityCounts.low })}
            </span>
          </span>
        )}
        <span className="pill tabular">
          {codebaseMode
            ? t('workbench:report.readFilesRatio', { read: fileStats.read, total: fileStats.total })
            : t('common:counts.files', { count: fileStats.total })}
        </span>
        {skillName && <span className="pill">{skillName}</span>}
        {model && <ModelMetaPill model={model} thinking={thinking} />}
        {usage && <TokenUsagePill usage={usage} toolCalls={toolCalls} model={model || undefined} />}
        {durationMs !== null && (
          <span className="pill tabular">
            {t('workbench:report.durationBadge', {
              duration: formatDuration(durationMs, { subSecond: true }),
            })}
          </span>
        )}
        {subagentCount > 0 && (
          <span className="pill tabular">
            {t('workbench:report.subagentBadge', { count: subagentCount })}
          </span>
        )}
      </div>
      <Markdown text={report.rawMarkdown} resolveFile={resolveFile} open={open} />
      {orchestration && (
        <EvidenceDisclosure
          key={`orch:${report.id}`}
          className="orchestration-evidence"
          summary={
            typeof orchestration.confirmedFindings === 'number'
              ? t('workbench:report.evidenceOrchestrationSummary', {
                  specialists: orchestration.specialistCount,
                  confirmed: orchestration.confirmedFindings,
                  filtered: orchestration.filteredFindings ?? 0,
                })
              : t('workbench:report.evidenceSubagentsSummary', {
                  specialists: orchestration.specialistCount,
                })
          }
        >
          <div className="orchestration-body">
            {orchestration.strategySummary && (
              <p className="orchestration-strategy">{orchestration.strategySummary}</p>
            )}
            <div className="lanes">
              {orchestration.lanes.map((lane) => (
                <div className={`lane ${lane.status}`} key={lane.id}>
                  <div className="lane-top">
                    <span className="lane-ic">
                      <Users size={13} />
                    </span>
                    <span className="lane-name" title={lane.name}>
                      {lane.name}
                    </span>
                    {lane.status === 'done' ? (
                      <Check size={13} className="lane-ok" />
                    ) : lane.status === 'failed' ? (
                      <AlertTriangle size={13} className="lane-fail" />
                    ) : (
                      <span className="lane-dot" />
                    )}
                  </div>
                  <div className="lane-role">{lane.role}</div>
                  <div className="lane-meta">
                    <span>
                      <Files size={10} /> {t('workbench:agent.readFiles', { count: lane.filesCount })}
                    </span>
                    {typeof lane.findings === 'number' && (
                      <span className={`fdg ${lane.findings ? '' : 'zero'}`}>
                        <AlertTriangle size={10} /> {t('common:counts.findings', { count: lane.findings })}
                      </span>
                    )}
                    {typeof lane.durationMs === 'number' && lane.durationMs > 0 && (
                      <span className="mono tabular">
                        {formatDuration(lane.durationMs, { subSecond: true })}
                      </span>
                    )}
                  </div>
                  {lane.summary && (
                    <ScrollArea axis="both" viewportClassName="lane-result">
                      {lane.summary}
                    </ScrollArea>
                  )}
                </div>
              ))}
            </div>
            {orchestration.rejectedFindings && orchestration.rejectedFindings.length > 0 && (
              <div className="orchestration-rejected">
                <h4>
                  {t('workbench:report.orchestrationRejectedHeading', {
                    count: orchestration.rejectedFindings.length,
                  })}
                </h4>
                <ul>
                  {orchestration.rejectedFindings.map((item, idx) => (
                    <li key={idx}>
                      <strong>{item.title}</strong>
                      {typeof item.confidence === 'number' && (
                        <span className="pill">
                          {t('workbench:report.orchestrationConfidence', {
                            score: Math.round(item.confidence),
                          })}
                        </span>
                      )}
                      <span>{item.reason}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        </EvidenceDisclosure>
      )}
      {codebaseMode ? (
        readFiles.length > 0 && (
          <EvidenceDisclosure
            key={`ev-codebase:${report.id}`}
            summary={t('workbench:report.evidenceCodebaseSummary', { count: readFiles.length })}
          >
            <div className="evidence-body">
              {(targetMeta?.items ?? []).map((item) => {
                const repoFiles = readFiles.filter((f) => f.repoId === item.repoId);
                if (!repoFiles.length) return null;
                return (
                  <section className="ev-repo" key={item.repoId}>
                    <h3>
                      {item.repoName} <small>{t('common:counts.files', { count: repoFiles.length })}</small>
                    </h3>
                    {repoFiles.map((file) => (
                      <button
                        className="history-file"
                        data-preview-trigger
                        key={`${file.repoId}:${file.path}`}
                        onClick={() =>
                          open?.({
                            kind: 'reportFile',
                            reportId: report.id,
                            repoId: file.repoId,
                            path: file.path,
                            title:
                              (targetMeta?.items.length ?? 0) > 1
                                ? `${item.repoName}/${file.path}`
                                : file.path,
                            position: 'drawer',
                            origin: 'right',
                          })
                        }
                      >
                        <span className="file-status modified">F</span>
                        <span>{file.path}</span>
                      </button>
                    ))}
                  </section>
                );
              })}
            </div>
          </EvidenceDisclosure>
        )
      ) : (
        <EvidenceDisclosure
          key={`ev-snapshot:${report.id}`}
          summary={t('workbench:report.evidenceSnapshotSummary', {
            repos: t('common:counts.repos', { count: report.snapshots.length }),
            files: t('common:counts.files', { count: totalFiles }),
          })}
        >
          <div className="evidence-body">
            {report.snapshots.map((snapshot) => (
              <section className="ev-repo" key={snapshot.id}>
                <h3>
                  {snapshot.repositoryDisplayName} <small>{snapshot.indexTreeOid.slice(0, 10)}</small>
                </h3>
                {snapshot.files.map((file) => (
                  <button
                    className="history-file"
                    data-preview-trigger
                    key={file.pathKey}
                    onClick={() =>
                      open?.({
                        kind: 'snapshot',
                        snapshotId: snapshot.id,
                        pathKey: file.pathKey,
                        title: file.displayPath,
                        position: 'drawer',
                        origin: 'right',
                      })
                    }
                  >
                    <span className={`file-status ${file.change}`}>{file.change[0].toUpperCase()}</span>
                    <span>{file.displayPath}</span>
                  </button>
                ))}
              </section>
            ))}
          </div>
        </EvidenceDisclosure>
      )}
    </article>
  );
});
