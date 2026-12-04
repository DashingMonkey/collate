import type { TFunction } from 'i18next';

export interface NormalizedUsage {
  inputTokens: number;
  outputTokens: number;
  totalTokens: number;
  cachedInputTokens?: number;
  reasoningTokens?: number;
}

export interface UsageBarSegments {
  uncachedInputPct: number;
  cachedInputPct: number;
  outputPct: number;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

function nonNegativeInt(value: unknown): number | undefined {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return undefined;
  return Math.round(value);
}

function pickNumber(obj: Record<string, unknown>, keys: readonly string[]): number | undefined {
  for (const key of keys) {
    const num = nonNegativeInt(obj[key]);
    if (num !== undefined) return num;
  }
  return undefined;
}

/**
 * 归一化各家模型服务返回的 token 用量结构：
 * - 兼容 OpenAI / DeepSeek / GLM / OpenRouter / Anthropic 风格及驼峰字段；
 * - 提取可选的缓存命中（cached_tokens / prompt_cache_hit_tokens）与推理思考（reasoning_tokens）明细；
 * - 若服务商未返回任何有效正数用量，返回 null，避免界面出现误导性的 "0 tokens"。
 */
export function normalizeUsage(raw: unknown): NormalizedUsage | null {
  const rec = asRecord(raw);
  if (!rec) return null;

  const rawInput = pickNumber(rec, ['prompt_tokens', 'input_tokens', 'inputTokens']);
  const rawOutput = pickNumber(rec, ['completion_tokens', 'output_tokens', 'outputTokens']);
  const rawTotal = pickNumber(rec, ['total_tokens', 'totalTokens']);

  const inputTokens = rawInput ?? 0;
  const outputTokens = rawOutput ?? 0;
  const summed = inputTokens + outputTokens;
  const totalTokens = rawTotal && rawTotal > 0 ? Math.max(rawTotal, summed) : summed;

  if (totalTokens <= 0) return null;

  const promptDetails = asRecord(rec.prompt_tokens_details) ?? asRecord(rec.input_tokens_details);
  const completionDetails = asRecord(rec.completion_tokens_details) ?? asRecord(rec.output_tokens_details);

  const rawCached =
    (promptDetails ? pickNumber(promptDetails, ['cached_tokens', 'cachedTokens']) : undefined) ??
    pickNumber(rec, [
      'prompt_cache_hit_tokens',
      'cache_read_input_tokens',
      'cached_tokens',
      'cachedInputTokens',
    ]);
  const rawReasoning =
    (completionDetails
      ? pickNumber(completionDetails, ['reasoning_tokens', 'reasoningTokens'])
      : undefined) ?? pickNumber(rec, ['reasoning_tokens', 'reasoningTokens']);

  const cachedInputTokens =
    rawCached && rawCached > 0 ? (inputTokens > 0 ? Math.min(rawCached, inputTokens) : rawCached) : undefined;
  const reasoningTokens =
    rawReasoning && rawReasoning > 0
      ? outputTokens > 0
        ? Math.min(rawReasoning, outputTokens)
        : rawReasoning
      : undefined;

  return {
    inputTokens,
    outputTokens,
    totalTokens,
    ...(cachedInputTokens !== undefined ? { cachedInputTokens } : {}),
    ...(reasoningTokens !== undefined ? { reasoningTokens } : {}),
  };
}

/** 从审查报告 metadata 提取归一化后的 token 用量。 */
export function reportUsage(report: { metadata?: Record<string, unknown> }): NormalizedUsage | null {
  return normalizeUsage(report.metadata?.usage);
}

/** 从审查报告 metadata 提取正整数工具调用次数。 */
export function reportToolCalls(report: { metadata?: Record<string, unknown> }): number | undefined {
  const value = nonNegativeInt(report.metadata?.toolCalls);
  return value && value > 0 ? value : undefined;
}

/** 紧凑格式化 token 数量（如 842 / 18.4k / 142k / 1.25M），避免出现 1000k 等临界毛刺。 */
export function formatTokenCompact(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return '0';
  const rounded = Math.round(count);
  if (rounded < 1_000) return String(rounded);
  if (rounded < 999_500) {
    if (rounded < 99_950) {
      const k = (rounded / 1_000).toFixed(1).replace(/\.0$/, '');
      return `${k}k`;
    }
    return `${Math.round(rounded / 1_000)}k`;
  }
  const m = rounded / 1_000_000;
  const text = (m < 10 ? m.toFixed(2) : m.toFixed(1)).replace(/\.?0+$/, '');
  return `${text}M`;
}

/** 精确千分位格式化 token 数量，使用固定分隔符避免跨平台区域差异。 */
export function formatTokenExact(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return '0';
  return Math.round(count).toLocaleString('en-US');
}

/** 生成用于原生 title 提示的单行用量摘要。 */
export function formatUsageSummaryTitle(usage: NormalizedUsage, toolCalls?: number, t?: TFunction): string {
  const parts: string[] = [];
  if (usage.inputTokens > 0 || usage.outputTokens > 0) {
    const input = formatTokenExact(usage.inputTokens);
    const output = formatTokenExact(usage.outputTokens);
    const inputDetail = usage.cachedInputTokens
      ? t
        ? t('common:usage.summaryInputCached', { input, cached: formatTokenExact(usage.cachedInputTokens) })
        : `输入 ${input}（含缓存 ${formatTokenExact(usage.cachedInputTokens)}）`
      : t
        ? t('common:usage.summaryInput', { input })
        : `输入 ${input}`;
    const outputDetail = usage.reasoningTokens
      ? t
        ? t('common:usage.summaryOutputReasoning', {
            output,
            reasoning: formatTokenExact(usage.reasoningTokens),
          })
        : `输出 ${output}（含推理 ${formatTokenExact(usage.reasoningTokens)}）`
      : t
        ? t('common:usage.summaryOutput', { output })
        : `输出 ${output}`;
    parts.push(inputDetail, outputDetail);
  }
  const total = formatTokenExact(usage.totalTokens);
  parts.push(t ? t('common:usage.summaryTotal', { total }) : `合计 ${total} tokens`);
  if (toolCalls && toolCalls > 0) {
    parts.push(t ? t('common:counts.toolCallsFull', { count: toolCalls }) : `${toolCalls} 次工具调用`);
  }
  return parts.join(' · ');
}

/** 计算输入（未缓存 / 缓存命中）与输出在堆叠进度条中的占比；无输入输出拆分时返回 null。 */
export function usageBarSegments(usage: NormalizedUsage): UsageBarSegments | null {
  const base = usage.inputTokens + usage.outputTokens;
  if (base <= 0) return null;
  const cached = Math.min(usage.cachedInputTokens ?? 0, usage.inputTokens);
  const uncachedInput = Math.max(0, usage.inputTokens - cached);
  return {
    uncachedInputPct: (uncachedInput / base) * 100,
    cachedInputPct: (cached / base) * 100,
    outputPct: (usage.outputTokens / base) * 100,
  };
}
