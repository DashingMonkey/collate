export interface SvgBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface ViewportSize {
  w: number;
  h: number;
}

export interface DiagramCamera {
  /** 视口中心对应的 SVG 坐标系 X。 */
  cx: number;
  /** 视口中心对应的 SVG 坐标系 Y。 */
  cy: number;
  /** 相对于基准适配尺寸的倍率（1 = 适配/重置状态）。 */
  zoom: number;
}

export const DIAGRAM_MIN_ZOOM = 0.25;
export const DIAGRAM_MAX_ZOOM = 8;
export const DIAGRAM_ZOOM_STEP = 1.25;

export function clampDiagramZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1;
  return Math.max(DIAGRAM_MIN_ZOOM, Math.min(DIAGRAM_MAX_ZOOM, zoom));
}

/** 从 SVG 根节点字符串解析基础 viewBox（若缺失则回退 width/height 属性）。 */
export function parseSvgViewBox(svgMarkup: string): SvgBox | null {
  const openTag = svgMarkup.match(/<svg\b[^>]*>/i)?.[0];
  if (!openTag) return null;
  const vbMatch = openTag.match(/\bviewBox\s*=\s*["']([^"']+)["']/i);
  if (vbMatch) {
    const nums = vbMatch[1]
      .trim()
      .split(/[\s,]+/)
      .map(Number);
    if (nums.length === 4 && nums.every(Number.isFinite) && nums[2] > 0 && nums[3] > 0) {
      return { x: nums[0], y: nums[1], w: nums[2], h: nums[3] };
    }
  }
  const widthMatch = openTag.match(/\bwidth\s*=\s*["']([0-9.]+)(?:px)?["']/i);
  const heightMatch = openTag.match(/\bheight\s*=\s*["']([0-9.]+)(?:px)?["']/i);
  const w = widthMatch ? Number(widthMatch[1]) : NaN;
  const h = heightMatch ? Number(heightMatch[1]) : NaN;
  if (Number.isFinite(w) && Number.isFinite(h) && w > 0 && h > 0) {
    return { x: 0, y: 0, w, h };
  }
  return null;
}

/** 为 SVG 根节点准备矢量缩放容器属性：移除 max-width 限制并占满视口。 */
export function prepareVectorSvgMarkup(svgMarkup: string): string {
  return svgMarkup.replace(/<svg\b([^>]*)>/i, (_full, attrs: string) => {
    const cleaned = attrs
      .replace(/\s*\bwidth\s*=\s*["'][^"']*["']/gi, '')
      .replace(/\s*\bheight\s*=\s*["'][^"']*["']/gi, '')
      .replace(/\s*\bpreserveAspectRatio\s*=\s*["'][^"']*["']/gi, '')
      .replace(/\s*\bstyle\s*=\s*["'][^"']*["']/gi, '');
    return `<svg${cleaned} width="100%" height="100%" preserveAspectRatio="xMidYMid meet">`;
  });
}

/** 计算给定视口下的居中适配比例（CSS px / SVG unit）。 */
export function computeFitScale(box: SvgBox, viewport: ViewportSize, padding = 24, maxScale = 1.5): number {
  const usableW = Math.max(40, viewport.w - padding * 2);
  const usableH = Math.max(40, viewport.h - padding * 2);
  if (box.w <= 0 || box.h <= 0) return 1;
  const raw = Math.min(usableW / box.w, usableH / box.h);
  if (!Number.isFinite(raw) || raw <= 0) return 1;
  return Math.min(raw, maxScale);
}

/** 为内联图表计算合理的初始容器高度，兼顾小图紧凑与大图舒展。 */
export function computeInlineHeight(box: SvgBox, containerWidth: number): number {
  const safeW = Math.max(240, containerWidth - 36);
  const naturalH = box.w > safeW ? (box.h * safeW) / box.w : box.h;
  return Math.round(Math.max(180, Math.min(460, naturalH + 36)));
}

/** 生成默认居中适配相机状态。 */
export function centeredCamera(box: SvgBox): DiagramCamera {
  return {
    cx: box.x + box.w / 2,
    cy: box.y + box.h / 2,
    zoom: 1,
  };
}

/** 由相机状态和视口尺寸精确推导 SVG viewBox，使矢量缩放始终保持像素级锐利。 */
export function computeViewBox(viewport: ViewportSize, fitScale: number, camera: DiagramCamera): SvgBox {
  const pxPerUnit = Math.max(0.01, fitScale * clampDiagramZoom(camera.zoom));
  const w = Math.max(1, viewport.w) / pxPerUnit;
  const h = Math.max(1, viewport.h) / pxPerUnit;
  return {
    x: camera.cx - w / 2,
    y: camera.cy - h / 2,
    w,
    h,
  };
}

export function formatViewBox(box: SvgBox): string {
  const round = (n: number) => Math.round(n * 1000) / 1000;
  return `${round(box.x)} ${round(box.y)} ${round(box.w)} ${round(box.h)}`;
}

/** 鼠标按住拖拽平移：指针移动 (dx, dy) CSS 像素，对应画布内容随鼠标等距移动。 */
export function panCameraBy(camera: DiagramCamera, dx: number, dy: number, fitScale: number): DiagramCamera {
  const pxPerUnit = Math.max(0.01, fitScale * clampDiagramZoom(camera.zoom));
  return {
    ...camera,
    cx: camera.cx - dx / pxPerUnit,
    cy: camera.cy - dy / pxPerUnit,
  };
}

/**
 * 以指针相对视口中心的像素偏移 (offsetX, offsetY) 为锚点缩放，
 * 保证缩放前后指针正下方的 SVG 坐标保持静止。
 */
export function zoomCameraAt(
  camera: DiagramCamera,
  targetZoom: number,
  offsetX: number,
  offsetY: number,
  fitScale: number,
): DiagramCamera {
  const prevZoom = clampDiagramZoom(camera.zoom);
  const nextZoom = clampDiagramZoom(targetZoom);
  if (nextZoom === prevZoom || fitScale <= 0) return { ...camera, zoom: nextZoom };
  const factor = (1 / prevZoom - 1 / nextZoom) / fitScale;
  return {
    cx: camera.cx + offsetX * factor,
    cy: camera.cy + offsetY * factor,
    zoom: nextZoom,
  };
}

export const DIAGRAM_MAX_SOURCE_LENGTH = 16000;

export type MermaidSanitizeResult =
  | { ok: true; source: string }
  | { ok: false; reason: 'too_large' | 'unsafe' | 'empty' };

/**
 * 预处理并校验 Mermaid 源码安全性：
 * - 自动剥离大模型常见的 `%%{init:...}%%` 指令与头部 YAML frontmatter 配置块（主题与安全级别由应用统一控制）；
 * - 精准拦截行首或分号后的 `click` 指令、`javascript:`/`vbscript:` 协议及可执行型 `data:` URI，
 *   避免误杀代码审查节点中的普通 URL（`https://...`）或字段名（如 `metadata:`、`data: null`）。
 */
export function sanitizeMermaidSource(raw: string): MermaidSanitizeResult {
  const withoutFrontmatter = raw.replace(/^\s*---[ \t]*\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/, '');
  const source = withoutFrontmatter.replace(/%%\{[\s\S]*?\}%%/g, '').trim();
  if (!source) return { ok: false, reason: 'empty' };
  if (source.length > DIAGRAM_MAX_SOURCE_LENGTH) {
    return { ok: false, reason: 'too_large' };
  }
  if (
    /(?:^|[\n;])\s*click\s+/i.test(source) ||
    /(?:\b(?:href|src)\s*=|\burl\s*\()\s*["']?\s*(?:javascript|vbscript)\s*:|\b(?:javascript|vbscript)\s*:\s*[A-Za-z_$(\/]/i.test(
      source,
    ) ||
    /\bdata\s*:\s*(?:text\/html|image\/svg\+xml|application\/(?:javascript|xhtml))/i.test(source)
  ) {
    return { ok: false, reason: 'unsafe' };
  }
  return { ok: true, source };
}

function escapeQuotedMermaidLabel(label: string): string {
  return label.replace(/"/g, "'");
}

function isMermaidSpecialRectShape(trimmed: string): boolean {
  return (
    /^\(.*\)$/.test(trimmed) ||
    /^\/.*\/$/.test(trimmed) ||
    /^\\.*\\$/.test(trimmed) ||
    /^\/.*\\$/.test(trimmed) ||
    /^\\.*\/$/.test(trimmed)
  );
}

/**
 * 首次 `mermaid.render()` 抛语法错误时的轻量清洗重试：
 * - 清理 `<br/>` 标签与中英文智能引号（避免把节点内中文引号裸替成 `"` 破坏语法）；
 * - 为 flowchart/graph 中含特殊字符的裸 `subgraph` 标题补齐 `subgraph sgN["..."]`；
 * - 为 flowchart/graph 中包含括号/尖括号/冒号/斜杠/引号但未加双引号的矩形 `[...]` 与菱形 `{...}` 节点补齐双引号。
 */
export function repairMermaidSyntax(source: string): string | null {
  let repaired = source.replace(/[“”]/g, '"').replace(/[‘’]/g, "'");

  if (/^\s*(?:flowchart|graph)\b/i.test(repaired)) {
    // 1. 暂时保护已成对双引号包裹的矩形/菱形节点，避免内部出现 `{...}`/`[...]` 时被二次改写破坏引号平衡
    const protectedLabels: string[] = [];
    repaired = repaired.replace(/\b[A-Za-z0-9_-]+(?:\["[^"\n]*"\]|\{"[^"\n]*"\})/g, (match) => {
      const idx = protectedLabels.push(match) - 1;
      return `\uE000${idx}\uE001`;
    });

    // 2. 为未加引号且含特殊符号的普通矩形 [...] 与菱形 {...} 节点补齐双引号
    const quoteFlowchartLabel = (
      full: string,
      nodeId: string,
      open: '[' | '{',
      close: ']' | '}',
      label: string,
    ): string => {
      const trimmed = label.trim();
      if (!trimmed) return full;
      if (open === '[' && isMermaidSpecialRectShape(trimmed)) return full;
      if (/^"[^"]*"$/.test(trimmed)) return full;
      if (trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2) {
        const inner = trimmed.slice(1, -1);
        return `${nodeId}${open}"${escapeQuotedMermaidLabel(inner)}"${close}`;
      }
      if (!/[()<>:&"/]/.test(trimmed)) return full;
      return `${nodeId}${open}"${escapeQuotedMermaidLabel(trimmed)}"${close}`;
    };

    repaired = repaired.replace(/(\b[A-Za-z0-9_-]+)\[([^[\]\n]+)\]/g, (full, nodeId: string, label: string) =>
      quoteFlowchartLabel(full, nodeId, '[', ']', label),
    );
    repaired = repaired.replace(/(\b[A-Za-z0-9_-]+)\{([^{}\n]+)\}/g, (full, nodeId: string, label: string) =>
      quoteFlowchartLabel(full, nodeId, '{', '}', label),
    );

    if (protectedLabels.length > 0) {
      repaired = repaired.replace(
        /\uE000(\d+)\uE001/g,
        (_m, idx: string) => protectedLabels[Number(idx)] ?? '',
      );
    }

    // 3. 最后再为裸 subgraph 标题补显式 id + 双引号，避免标题内含 `]` 时被节点正则截断
    let subgraphSeq = 0;
    const nextSubgraphId = () => {
      let candidate = `sg_${++subgraphSeq}`;
      while (new RegExp(`\\b${candidate}\\b`).test(repaired)) {
        candidate = `sg_${++subgraphSeq}`;
      }
      return candidate;
    };

    repaired = repaired.replace(
      /^([ \t]*subgraph[ \t]+)(.+?)[ \t]*$/gim,
      (full, prefix: string, rawRest: string) => {
        const rest = rawRest.trim();
        if (!rest) return full;
        // 豁免简单单标识符（`subgraph auth`）或显式 id + 可选空白 + [title]（`subgraph ide1 [one]` / `subgraph sg1["标题"]`）
        if (/^[A-Za-z0-9_-]+(?:\s*\[[^\n]*\])?$/.test(rest)) return full;
        // 已被干净双引号包裹的标题（内部无裸双引号）
        if (/^"[^"]*"$/.test(rest)) return full;
        const unwrapped =
          rest.startsWith('"') && rest.endsWith('"') && rest.length >= 2 ? rest.slice(1, -1) : rest;
        return `${prefix}${nextSubgraphId()}["${escapeQuotedMermaidLabel(unwrapped)}"]`;
      },
    );
  }

  repaired = repaired.replace(/<br\s*\/?>/gi, '\n');

  return repaired !== source ? repaired : null;
}

export interface StreamingMarkdownResult {
  markdown: string;
  hasPendingMermaid: boolean;
}

/**
 * 流式 Markdown 预处理：
 * - 检测到末尾尚未闭合的 ` ```mermaid ` 代码块时，将其从正文截断并标记 `hasPendingMermaid`，
 *   由 UI 展示流程图 Loading 占位，避免直接裸露流式源码；
 * - 对末尾尚未换行的半截围栏前缀（如 `` ` ``、` ```m `、` ```mer `）做缓冲，防止首帧闪烁；
 * - 已闭合的 Mermaid 代码块正常保留在 `markdown` 中，供组件立刻渲染，不阻塞后续正文流式输出。
 */
export function prepareStreamingMarkdown(text: string): StreamingMarkdownResult {
  if (!text) return { markdown: '', hasPendingMermaid: false };

  let openFence: { char: '`' | '~'; len: number; isMermaid: boolean; startIndex: number } | null = null;
  let offset = 0;

  while (offset < text.length) {
    const nl = text.indexOf('\n', offset);
    const hasNewline = nl !== -1;
    const lineEnd = hasNewline ? nl : text.length;
    const rawLine = text.slice(offset, lineEnd);
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;

    if (!openFence) {
      if (!hasNewline) {
        // 缓冲末尾尚未换行的半截围栏开头，避免闪烁 ``` 或 ```mer
        const partialFence = line.match(/^[ ]{0,3}(`{1,2}|~{1,2})[ \t]*$/);
        if (partialFence) {
          return { markdown: text.slice(0, offset).trimEnd(), hasPendingMermaid: false };
        }
        const openMatch = line.match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*([^\n]*)$/);
        if (openMatch) {
          const info = openMatch[2].trim().toLowerCase();
          if (info === 'mermaid' || info.startsWith('mermaid ')) {
            return { markdown: text.slice(0, offset).trimEnd(), hasPendingMermaid: true };
          }
          if (info === '' || 'mermaid'.startsWith(info)) {
            return { markdown: text.slice(0, offset).trimEnd(), hasPendingMermaid: false };
          }
        }
      } else {
        const openMatch = line.match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*([^\n]*)$/);
        if (openMatch) {
          const fence = openMatch[1];
          const info = openMatch[2].trim();
          openFence = {
            char: fence[0] as '`' | '~',
            len: fence.length,
            isMermaid: /^mermaid(?:\s|$)/i.test(info),
            startIndex: offset,
          };
        }
      }
    } else {
      const closeMatch = line.match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*$/);
      if (closeMatch && closeMatch[1][0] === openFence.char && closeMatch[1].length >= openFence.len) {
        openFence = null;
      }
    }

    offset = hasNewline ? nl + 1 : text.length;
  }

  if (openFence?.isMermaid) {
    return {
      markdown: text.slice(0, openFence.startIndex).trimEnd(),
      hasPendingMermaid: true,
    };
  }
  return { markdown: text, hasPendingMermaid: false };
}
