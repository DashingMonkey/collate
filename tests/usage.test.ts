import { describe, expect, it } from 'vitest';
import { createCollateI18n } from '../shared/i18n';
import {
  formatTokenCompact,
  formatTokenExact,
  formatUsageSummaryTitle,
  normalizeUsage,
  reportToolCalls,
  reportUsage,
  usageBarSegments,
} from '../src/usage';

describe('token usage normalization across providers', () => {
  it('returns null for missing, invalid, empty, or zero usage payloads', () => {
    expect(normalizeUsage(undefined)).toBeNull();
    expect(normalizeUsage(null)).toBeNull();
    expect(normalizeUsage('invalid')).toBeNull();
    expect(normalizeUsage([])).toBeNull();
    expect(normalizeUsage({})).toBeNull();
    expect(normalizeUsage({ prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 })).toBeNull();
    expect(normalizeUsage({ prompt_tokens: -5, completion_tokens: Number.NaN })).toBeNull();
  });

  it('normalizes OpenAI / GLM style usage including cached and reasoning details', () => {
    expect(
      normalizeUsage({
        prompt_tokens: 15210,
        completion_tokens: 3210,
        total_tokens: 18420,
        prompt_tokens_details: { cached_tokens: 11400 },
        completion_tokens_details: { reasoning_tokens: 1850 },
      }),
    ).toEqual({
      inputTokens: 15210,
      outputTokens: 3210,
      totalTokens: 18420,
      cachedInputTokens: 11400,
      reasoningTokens: 1850,
    });
  });

  it('normalizes DeepSeek cache hit fields and derives total when omitted', () => {
    expect(
      normalizeUsage({
        prompt_tokens: 12000,
        completion_tokens: 2400,
        prompt_cache_hit_tokens: 9000,
        prompt_cache_miss_tokens: 3000,
      }),
    ).toEqual({
      inputTokens: 12000,
      outputTokens: 2400,
      totalTokens: 14400,
      cachedInputTokens: 9000,
    });
  });

  it('normalizes camelCase usage and Anthropic snake_case fields', () => {
    expect(normalizeUsage({ inputTokens: 800, outputTokens: 200, totalTokens: 1000 })).toEqual({
      inputTokens: 800,
      outputTokens: 200,
      totalTokens: 1000,
    });
    expect(
      normalizeUsage({
        input_tokens: 5000,
        output_tokens: 1200,
        cache_read_input_tokens: 6500,
        output_tokens_details: { reasoning_tokens: 2000 },
      }),
    ).toEqual({
      inputTokens: 5000,
      outputTokens: 1200,
      totalTokens: 6200,
      cachedInputTokens: 5000,
      reasoningTokens: 1200,
    });
  });

  it('accepts total-only usage payloads without fabricating input/output splits', () => {
    const usage = normalizeUsage({ total_tokens: 5000 });
    expect(usage).toEqual({ inputTokens: 0, outputTokens: 0, totalTokens: 5000 });
    expect(usageBarSegments(usage!)).toBeNull();
    expect(formatUsageSummaryTitle(usage!)).toBe('合计 5,000 tokens');
  });

  it('extracts report usage and positive tool call counts safely', () => {
    expect(reportUsage({ metadata: { usage: { prompt_tokens: 10, completion_tokens: 5 } } })).toEqual({
      inputTokens: 10,
      outputTokens: 5,
      totalTokens: 15,
    });
    expect(reportUsage({ metadata: {} })).toBeNull();
    expect(reportToolCalls({ metadata: { toolCalls: 6 } })).toBe(6);
    expect(reportToolCalls({ metadata: { toolCalls: 0 } })).toBeUndefined();
    expect(reportToolCalls({ metadata: {} })).toBeUndefined();
  });
});

describe('token usage formatting and breakdown segments', () => {
  it('formats compact and exact counts cleanly across boundary values', () => {
    expect(formatTokenCompact(0)).toBe('0');
    expect(formatTokenCompact(842)).toBe('842');
    expect(formatTokenCompact(1000)).toBe('1k');
    expect(formatTokenCompact(1540)).toBe('1.5k');
    expect(formatTokenCompact(18420)).toBe('18.4k');
    expect(formatTokenCompact(99949)).toBe('99.9k');
    expect(formatTokenCompact(99950)).toBe('100k');
    expect(formatTokenCompact(142300)).toBe('142k');
    expect(formatTokenCompact(999499)).toBe('999k');
    expect(formatTokenCompact(999500)).toBe('1M');
    expect(formatTokenCompact(1250000)).toBe('1.25M');
    expect(formatTokenCompact(12400000)).toBe('12.4M');

    expect(formatTokenExact(18420)).toBe('18,420');
    expect(formatTokenExact(0)).toBe('0');
  });

  it('computes stacked bar percentages and readable hover summary title', () => {
    const usage = normalizeUsage({
      prompt_tokens: 15000,
      completion_tokens: 5000,
      total_tokens: 20000,
      prompt_cache_hit_tokens: 10000,
      completion_tokens_details: { reasoning_tokens: 2000 },
    })!;
    const seg = usageBarSegments(usage)!;
    expect(seg.uncachedInputPct).toBeCloseTo(25, 5);
    expect(seg.cachedInputPct).toBeCloseTo(50, 5);
    expect(seg.outputPct).toBeCloseTo(25, 5);
    expect(formatUsageSummaryTitle(usage, 6)).toBe(
      '输入 15,000（含缓存 10,000） · 输出 5,000（含推理 2,000） · 合计 20,000 tokens · 6 次工具调用',
    );
    const en = createCollateI18n('en');
    expect(formatUsageSummaryTitle(usage, 6, en.t)).toBe(
      'Input 15,000 (10,000 cached) · Output 5,000 (2,000 reasoning) · Total 20,000 tokens · 6 tool calls',
    );
    expect(formatUsageSummaryTitle(normalizeUsage({ total_tokens: 5000 })!, undefined, en.t)).toBe(
      'Total 5,000 tokens',
    );
  });
});
