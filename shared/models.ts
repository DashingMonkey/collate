import type { TFunction } from 'i18next';
import type { ModelSettings, Profile, ProfileConfig, ThinkingMode } from './types';

export const DEFAULT_EXCLUSIONS = ['.env*', '*.pem', '*.key', 'id_rsa', 'id_ed25519'];

export const MAX_INPUT_BYTES_CEILING = 4_000_000;
export const DEFAULT_MAX_INPUT_BYTES = 2_000_000;
export const MAX_CONTEXT_TOKENS_CEILING = 10_000_000;
export const MIN_CONTEXT_TOKENS = 4_096;
export const DEFAULT_CONTEXT_TOKENS = 128_000;
export const MAX_OUTPUT_TOKENS_CEILING = 131_072;
export const MIN_OUTPUT_TOKENS = 256;
export const DEFAULT_MAX_OUTPUT_TOKENS = 16_384;
export const DEFAULT_MAX_TOOL_CALLS = 48;
export const MIN_MAX_CONCURRENCY = 0;
export const MAX_MAX_CONCURRENCY = 8;
export const DEFAULT_MAX_CONCURRENCY = 4;
export const DEFAULT_TIMEOUT_SECONDS = 240;

export function normalizeMaxConcurrency(value: unknown, fallback = DEFAULT_MAX_CONCURRENCY): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return fallback;
  return Math.max(MIN_MAX_CONCURRENCY, Math.min(MAX_MAX_CONCURRENCY, Math.round(value)));
}

export const CONTEXT_TOKEN_PRESETS = [
  { label: '128K', value: 128_000 },
  { label: '256K', value: 256_000 },
  { label: '512K', value: 512_000 },
  { label: '1M', value: 1_000_000 },
] as const;

export const OUTPUT_TOKEN_PRESETS = [
  { label: '16K', value: 16_384 },
  { label: '32K', value: 32_768 },
  { label: '64K', value: 65_536 },
  { label: '128K', value: 131_072 },
] as const;

export const THINKING_MODES: readonly ThinkingMode[] = [
  'default',
  'enabled',
  'disabled',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
] as const;

export function isThinkingMode(value: unknown): value is ThinkingMode {
  return typeof value === 'string' && (THINKING_MODES as readonly string[]).includes(value);
}

export function isThinkingActiveMode(mode: ThinkingMode): boolean {
  return (
    mode === 'enabled' ||
    mode === 'low' ||
    mode === 'medium' ||
    mode === 'high' ||
    mode === 'xhigh' ||
    mode === 'max'
  );
}

export type ThinkingEffortShortKey =
  | 'settings:providers.thinkingLowShort'
  | 'settings:providers.thinkingMediumShort'
  | 'settings:providers.thinkingHighShort'
  | 'settings:providers.thinkingXHighShort'
  | 'settings:providers.thinkingMaxShort';

export function thinkingEffortShortKey(mode: ThinkingMode): ThinkingEffortShortKey | null {
  switch (mode) {
    case 'low':
      return 'settings:providers.thinkingLowShort';
    case 'medium':
      return 'settings:providers.thinkingMediumShort';
    case 'high':
      return 'settings:providers.thinkingHighShort';
    case 'xhigh':
      return 'settings:providers.thinkingXHighShort';
    case 'max':
      return 'settings:providers.thinkingMaxShort';
    default:
      return null;
  }
}

export type ThinkingModeLabelKey =
  | 'settings:providers.thinkingDefault'
  | 'settings:providers.thinkingEnabled'
  | 'settings:providers.thinkingDisabled'
  | 'settings:providers.thinkingLow'
  | 'settings:providers.thinkingMedium'
  | 'settings:providers.thinkingHigh'
  | 'settings:providers.thinkingXHigh'
  | 'settings:providers.thinkingMax';

export function thinkingModeLabelKey(mode: ThinkingMode): ThinkingModeLabelKey {
  switch (mode) {
    case 'enabled':
      return 'settings:providers.thinkingEnabled';
    case 'disabled':
      return 'settings:providers.thinkingDisabled';
    case 'low':
      return 'settings:providers.thinkingLow';
    case 'medium':
      return 'settings:providers.thinkingMedium';
    case 'high':
      return 'settings:providers.thinkingHigh';
    case 'xhigh':
      return 'settings:providers.thinkingXHigh';
    case 'max':
      return 'settings:providers.thinkingMax';
    default:
      return 'settings:providers.thinkingDefault';
  }
}

export interface ModelSpec {
  id: string;
  label?: string;
  contextTokens: number;
  maxOutputTokens: number;
  recommendedInputBytes: number;
  supportsThinking?: boolean;
  supportsTools?: boolean;
}

export interface ProviderPreset {
  id: string;
  name: string;
  provider: ProfileConfig['provider'];
  baseUrl: string;
  keyOptional?: boolean;
  defaultEnvVar?: string;
  placeholderModel?: string;
  models: ModelSpec[];
}

export const PROVIDER_PRESETS: ProviderPreset[] = [
  {
    id: 'deepseek',
    name: 'DeepSeek',
    provider: 'deepseek',
    baseUrl: 'https://api.deepseek.com',
    defaultEnvVar: 'DEEPSEEK_API_KEY',
    placeholderModel: 'deepseek-flash',
    models: [
      {
        id: 'deepseek-flash',
        label: 'DeepSeek Flash',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'deepseek-v4-pro',
        label: 'DeepSeek V4 Pro',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'glm',
    name: '智谱 GLM',
    provider: 'glm',
    baseUrl: 'https://open.bigmodel.cn/api/paas/v4',
    defaultEnvVar: 'ZHIPU_API_KEY',
    placeholderModel: 'glm-5.3-flash',
    models: [
      {
        id: 'glm-5.4',
        label: 'GLM-5.4',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'glm-5.3-flash',
        label: 'GLM-5.3 Flash',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'glm-5.3',
        label: 'GLM-5.3',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'openai',
    name: 'OpenAI',
    provider: 'compatible',
    baseUrl: 'https://api.openai.com/v1',
    defaultEnvVar: 'OPENAI_API_KEY',
    placeholderModel: 'gpt-6.2-sol',
    models: [
      {
        id: 'gpt-6.2-sol',
        label: 'GPT-6.2 Sol',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'gpt-6.2-astra',
        label: 'GPT-6.2 Astra',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'gpt-6.1-terra',
        label: 'GPT-6.1 Terra',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'gemini',
    name: 'Google Gemini',
    provider: 'compatible',
    baseUrl: 'https://generativelanguage.googleapis.com/v1beta/openai',
    defaultEnvVar: 'GEMINI_API_KEY',
    placeholderModel: 'gemini-4-neon',
    models: [
      {
        id: 'gemini-4-neon',
        label: 'Gemini 4 Neon',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'gemini-4-carbon',
        label: 'Gemini 4 Carbon',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'gemini-4-hydrogen',
        label: 'Gemini 4 Hydrogen',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'openrouter',
    name: 'OpenRouter',
    provider: 'compatible',
    baseUrl: 'https://openrouter.ai/api/v1',
    defaultEnvVar: 'OPENROUTER_API_KEY',
    placeholderModel: 'anthropic/claude-sonnet-5.5',
    models: [],
  },
  {
    id: 'dashscope',
    name: '阿里云百炼',
    provider: 'compatible',
    baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
    defaultEnvVar: 'DASHSCOPE_API_KEY',
    placeholderModel: 'qwen4-max',
    models: [
      {
        id: 'qwen4-max',
        label: 'Qwen4 Max',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'qwen3.8-max',
        label: 'Qwen3.8 Max',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
      {
        id: 'qwen3.7-plus',
        label: 'Qwen3.7 Plus',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'volcengine',
    name: '火山方舟',
    provider: 'compatible',
    baseUrl: 'https://ark.cn-beijing.volces.com/api/v3',
    defaultEnvVar: 'ARK_API_KEY',
    placeholderModel: 'doubao-seed-evolving',
    models: [
      {
        id: 'doubao-seed-evolving',
        label: 'Doubao Seed Evolving',
        contextTokens: 1_000_000,
        maxOutputTokens: 32_768,
        recommendedInputBytes: 4_000_000,
        supportsThinking: true,
        supportsTools: true,
      },
    ],
  },
  {
    id: 'siliconflow',
    name: '硅基流动',
    provider: 'compatible',
    baseUrl: 'https://api.siliconflow.cn/v1',
    defaultEnvVar: 'SILICONFLOW_API_KEY',
    placeholderModel: 'deepseek-ai/DeepSeek-V4.1-Flash',
    models: [],
  },
  {
    id: 'ollama',
    name: 'Ollama（本机）',
    provider: 'compatible',
    baseUrl: 'http://127.0.0.1:11434/v1',
    keyOptional: true,
    placeholderModel: 'qwen3-coder',
    models: [],
  },
  {
    id: 'lmstudio',
    name: 'LM Studio（本机）',
    provider: 'compatible',
    baseUrl: 'http://127.0.0.1:1234/v1',
    keyOptional: true,
    placeholderModel: 'local-model',
    models: [],
  },
  {
    id: 'compatible',
    name: '自定义 OpenAI 兼容',
    provider: 'compatible',
    baseUrl: '',
    placeholderModel: 'model-id',
    models: [],
  },
];

const ALL_SPECS: ModelSpec[] = PROVIDER_PRESETS.flatMap((preset) => preset.models);

/** 根据模型 ID 查询已知规格（支持精确匹配与带厂商前缀/标签/日期后缀的家族匹配，兼容新老模型）。 */
export function lookupModelSpec(modelId: string): ModelSpec | null {
  const normalized = modelId.trim().toLowerCase();
  if (!normalized) return null;
  const withoutVendor = normalized.includes('/')
    ? normalized.slice(normalized.lastIndexOf('/') + 1)
    : normalized;
  const bare = withoutVendor.replace(/:[^/]+$/, '');
  const exact = ALL_SPECS.find((s) => {
    const sid = s.id.toLowerCase();
    return sid === normalized || sid === withoutVendor || sid === bare;
  });
  if (exact) return exact;
  if (/deepseek[-_.]?(v4(\.\d+)?[-_.]?)?flash/i.test(bare) || /deepseek[-_.]?v4[-_.]?pro/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/deepseek[-_.]?(r1|reasoner)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 128_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/deepseek[-_.]?(v3|chat)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 128_000,
      maxOutputTokens: 8_192,
      recommendedInputBytes: 2_000_000,
      supportsThinking: false,
      supportsTools: true,
    };
  }
  if (/^glm-5(\.\d+)?/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^glm-4\.7/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 200_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: !bare.includes('flash'),
      supportsTools: true,
    };
  }
  if (/^gpt-6(\.\d+)?/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^gpt-5/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 400_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^o[134]([-_.]|$)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 200_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 2_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^gpt-4\.1/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: false,
      supportsTools: true,
    };
  }
  if (/claude[-_.]?(sonnet|opus|haiku|fable|3\.7|4|5)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 200_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/gemini[-_.]?(2\.5|3|4)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^qwen(3\.[7-9]|4)([-_.]|$)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/qwen3[-_.]?coder[-_.]?plus/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: false,
      supportsTools: true,
    };
  }
  if (/qwen3[-_.]?coder/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 256_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: false,
      supportsTools: true,
    };
  }
  if (/^qwq([-_.]|$)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 128_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^qwen[-_.]?max([-_.]|$)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 128_000,
      maxOutputTokens: 8_192,
      recommendedInputBytes: 2_000_000,
      supportsThinking: false,
      supportsTools: true,
    };
  }
  if (/^doubao[-_.]?seed[-_.]?(2|evolving)/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 1_000_000,
      maxOutputTokens: 32_768,
      recommendedInputBytes: 4_000_000,
      supportsThinking: true,
      supportsTools: true,
    };
  }
  if (/^doubao[-_.]?seed[-_.]?1/i.test(bare)) {
    return {
      id: modelId,
      contextTokens: 256_000,
      maxOutputTokens: 16_384,
      recommendedInputBytes: 2_000_000,
      supportsThinking: bare.includes('thinking'),
      supportsTools: true,
    };
  }
  return null;
}

/** 根据模型上下文自动推算开箱即用的预算默认值（默认至少 2M，长上下文模型直接给到 4M）。 */
export function recommendedBudgetForModel(modelId: string, overrideContextTokens?: number) {
  const spec = lookupModelSpec(modelId);
  const contextTokens = overrideContextTokens ?? spec?.contextTokens;
  const maxInputBytes =
    contextTokens && contextTokens >= 500_000
      ? MAX_INPUT_BYTES_CEILING
      : (spec?.recommendedInputBytes ?? DEFAULT_MAX_INPUT_BYTES);
  const maxOutputTokens = spec?.maxOutputTokens ?? DEFAULT_MAX_OUTPUT_TOKENS;
  return {
    contextTokens,
    maxInputBytes,
    maxOutputTokens,
    supportsThinking: spec?.supportsThinking ?? false,
    supportsTools: spec?.supportsTools ?? true,
  };
}

export function formatContextTokens(tokens?: number): string {
  if (!tokens || tokens <= 0) return '';
  if (tokens < 1_000) {
    return `${tokens}`;
  }
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (tokens % 1000 !== 0 && tokens % 1024 === 0 && tokens <= 262_144) {
    return `${tokens / 1024}K`;
  }
  return `${Math.round(tokens / 1000)}K`;
}

export type EffectiveValueSource = 'custom' | 'remote' | 'builtin' | 'fallback';

export interface EffectiveModelConfig {
  modelId: string;
  contextTokens: number;
  contextSource: EffectiveValueSource;
  maxOutputTokens: number;
  outputSource: EffectiveValueSource;
  outputClamped: boolean;
  thinking: ThinkingMode;
  thinkingOverridden: boolean;
  toolsEnabled: boolean;
  toolsOverridden: boolean;
  maxConcurrency: number;
  concurrencyOverridden: boolean;
  supportsThinking: boolean | null;
  hasCustomOverride: boolean;
  rawOverride?: ModelSettings;
}

/**
 * 获取模型用于展示的已知上下文窗口（优先持久化的模型覆盖/远端元数据，再回退内置规格表）。
 * 未知模型返回 `undefined`（展示层隐藏空标签，运行层再回退安全默认值）。
 */
export function modelContextTokens(
  config: Pick<ProfileConfig, 'modelSettings'>,
  modelId: string,
): number | undefined {
  const saved = config.modelSettings?.[modelId]?.contextTokens;
  if (typeof saved === 'number' && saved > 0) return saved;
  return lookupModelSpec(modelId)?.contextTokens;
}

/** 按「模型级覆盖 → 远端持久化元数据 → 内置模型规格 → 服务商/安全默认」解析单个模型的生效参数。 */
export function resolveEffectiveModelConfig(
  config: Pick<
    ProfileConfig,
    'modelSettings' | 'maxOutputTokens' | 'maxToolCalls' | 'maxConcurrency' | 'thinking'
  >,
  modelId: string,
): EffectiveModelConfig {
  const raw = config.modelSettings?.[modelId];
  const spec = lookupModelSpec(modelId);

  let contextTokens = DEFAULT_CONTEXT_TOKENS;
  let contextSource: EffectiveValueSource = 'fallback';
  if (typeof raw?.contextTokens === 'number' && raw.contextTokens > 0) {
    contextTokens = raw.contextTokens;
    contextSource = raw.contextSource === 'remote' ? 'remote' : 'custom';
  } else if (spec?.contextTokens) {
    contextTokens = spec.contextTokens;
    contextSource = 'builtin';
  }

  let maxOutputTokens = config.maxOutputTokens > 0 ? config.maxOutputTokens : DEFAULT_MAX_OUTPUT_TOKENS;
  let outputSource: EffectiveValueSource = 'fallback';
  if (typeof raw?.maxOutputTokens === 'number' && raw.maxOutputTokens > 0) {
    maxOutputTokens = raw.maxOutputTokens;
    outputSource = 'custom';
  } else if (spec?.maxOutputTokens) {
    maxOutputTokens = spec.maxOutputTokens;
    outputSource = 'builtin';
  }

  // 与后端 ProfileConfig::apply_model_settings 保持一致：已知上下文窗口时，输出上限须小于上下文。
  let outputClamped = false;
  if (contextSource !== 'fallback' && maxOutputTokens >= contextTokens) {
    maxOutputTokens = Math.max(Math.floor(contextTokens / 2), MIN_OUTPUT_TOKENS);
    outputClamped = true;
  }

  const thinking: ThinkingMode = raw?.thinking ?? config.thinking ?? 'default';
  const thinkingOverridden = Boolean(raw?.thinking && raw.thinking !== 'default');

  const providerToolsEnabled = (config.maxToolCalls ?? DEFAULT_MAX_TOOL_CALLS) > 0;
  const toolsEnabled = typeof raw?.toolsEnabled === 'boolean' ? raw.toolsEnabled : providerToolsEnabled;
  const toolsOverridden = typeof raw?.toolsEnabled === 'boolean';

  const providerConcurrency = normalizeMaxConcurrency(config.maxConcurrency, DEFAULT_MAX_CONCURRENCY);
  const concurrencyOverridden =
    typeof raw?.maxConcurrency === 'number' && Number.isFinite(raw.maxConcurrency);
  const maxConcurrency = concurrencyOverridden
    ? normalizeMaxConcurrency(raw.maxConcurrency, providerConcurrency)
    : providerConcurrency;

  const hasCustomOverride =
    contextSource === 'custom' ||
    outputSource === 'custom' ||
    Boolean(raw?.thinking) ||
    toolsOverridden ||
    concurrencyOverridden;

  return {
    modelId,
    contextTokens,
    contextSource,
    maxOutputTokens,
    outputSource,
    outputClamped,
    thinking,
    thinkingOverridden,
    toolsEnabled,
    toolsOverridden,
    maxConcurrency,
    concurrencyOverridden,
    supportsThinking: spec ? Boolean(spec.supportsThinking) : null,
    hasCustomOverride,
    rawOverride: raw,
  };
}

/** 清理已移除模型的孤立条目以及空对象，保持落盘 JSON 紧凑。 */
export function sanitizeModelSettings(
  modelSettings: Record<string, ModelSettings> | undefined,
  allowedModels: readonly string[],
): Record<string, ModelSettings> | undefined {
  if (!modelSettings) return undefined;
  const allowed = new Set(allowedModels);
  const next: Record<string, ModelSettings> = {};
  for (const [id, entry] of Object.entries(modelSettings)) {
    if (!allowed.has(id) || !entry) continue;
    const cleaned: ModelSettings = {};
    if (
      typeof entry.contextTokens === 'number' &&
      Number.isFinite(entry.contextTokens) &&
      entry.contextTokens > 0
    ) {
      cleaned.contextTokens = Math.max(
        MIN_CONTEXT_TOKENS,
        Math.min(MAX_CONTEXT_TOKENS_CEILING, Math.round(entry.contextTokens)),
      );
      if (entry.contextSource === 'remote' || entry.contextSource === 'custom') {
        cleaned.contextSource = entry.contextSource;
      }
    }
    if (
      typeof entry.maxOutputTokens === 'number' &&
      Number.isFinite(entry.maxOutputTokens) &&
      entry.maxOutputTokens > 0
    ) {
      cleaned.maxOutputTokens = Math.max(
        MIN_OUTPUT_TOKENS,
        Math.min(MAX_OUTPUT_TOKENS_CEILING, Math.round(entry.maxOutputTokens)),
      );
    }
    if (isThinkingMode(entry.thinking)) {
      cleaned.thinking = entry.thinking;
    }
    if (typeof entry.toolsEnabled === 'boolean') {
      cleaned.toolsEnabled = entry.toolsEnabled;
    }
    if (
      typeof entry.maxConcurrency === 'number' &&
      Number.isFinite(entry.maxConcurrency) &&
      entry.maxConcurrency >= 0
    ) {
      cleaned.maxConcurrency = normalizeMaxConcurrency(entry.maxConcurrency);
    }
    if (Object.keys(cleaned).length > 0) {
      next[id] = cleaned;
    }
  }
  return Object.keys(next).length > 0 ? next : undefined;
}

/**
 * 为服务商级 `maxInputBytes` 兜底计算合理的本地 HTTP 请求体护栏（保证不为 0，
 * 并自动升级旧版偏小配置，防止大上下文模型被旧的 200KB 硬上限误拦截）。
 */
export function deriveProviderInputBytes(
  config: Pick<ProfileConfig, 'model' | 'models' | 'modelSettings' | 'maxInputBytes'>,
): number {
  const models = profileModels(config);
  const maxCtx = models.reduce((acc, id) => {
    const ctx = modelContextTokens(config, id) ?? 0;
    return Math.max(acc, ctx);
  }, 0);
  const recommended = maxCtx >= 500_000 ? MAX_INPUT_BYTES_CEILING : DEFAULT_MAX_INPUT_BYTES;
  const current = Number.isFinite(config.maxInputBytes) ? Math.round(config.maxInputBytes) : 0;
  return Math.min(MAX_INPUT_BYTES_CEILING, Math.max(recommended, current));
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1_000_000) {
    const mb = bytes / 1_000_000;
    return `${Number.isInteger(mb) ? mb : mb.toFixed(1)} MB`;
  }
  return `${Math.round(bytes / 1000)} KB`;
}

/** 预览最终发往模型服务的 Chat Completions 完整地址，避免用户误加或漏加 /v1。 */
export function previewChatEndpoint(baseUrl: string): string {
  const trimmed = baseUrl.trim();
  if (!trimmed) return '';
  try {
    const url = new URL(trimmed);
    url.pathname = url.pathname.replace(/\/+$/, '') + '/chat/completions';
    return url.href;
  } catch {
    return '';
  }
}

export function profileModels(config: Pick<ProfileConfig, 'model' | 'models'>): string[] {
  const list = Array.isArray(config.models) ? config.models.filter((m) => Boolean(m.trim())) : [];
  if (config.model && !list.includes(config.model)) return [config.model, ...list];
  return list;
}

/** 判断模型服务凭据是否已就绪（供设置面板与顶部模型选择器复用，保持状态圆点一致）。 */
export function isProfileReady(
  profile: Pick<Profile, 'config' | 'hasKey' | 'keyStatus' | 'envReady'>,
): boolean {
  const preset = findPreset(profile.config.presetId, profile.config.provider, profile.config.baseUrl);
  const mode = profile.config.authMode ?? 'stored';
  if (mode === 'none') return true;
  if (mode === 'env') return Boolean(profile.envReady);
  return (
    (profile.hasKey && (!profile.keyStatus || profile.keyStatus === 'ok')) || Boolean(preset?.keyOptional)
  );
}

export function findPreset(
  presetId?: string,
  provider?: string,
  baseUrl?: string,
): ProviderPreset | undefined {
  if (presetId) {
    const hit = PROVIDER_PRESETS.find((p) => p.id === presetId);
    if (hit) return hit;
  }
  if (baseUrl) {
    const normalized = baseUrl.trim().replace(/\/+$/, '').toLowerCase();
    const hit = PROVIDER_PRESETS.find(
      (p) => p.baseUrl && p.baseUrl.replace(/\/+$/, '').toLowerCase() === normalized,
    );
    if (hit) return hit;
  }
  if (provider === 'deepseek' || provider === 'glm') {
    return PROVIDER_PRESETS.find((p) => p.id === provider);
  }
  return undefined;
}

export function presetDisplayName(preset: ProviderPreset, t: TFunction): string {
  return t(`common:presets.${preset.id}`, { defaultValue: preset.name });
}

export function buildPresetConfig(
  preset: ProviderPreset,
  exclusions: string[] = DEFAULT_EXCLUSIONS,
): ProfileConfig {
  const firstModel = preset.models[0]?.id ?? '';
  const budget = recommendedBudgetForModel(firstModel);
  return {
    provider: preset.provider,
    presetId: preset.id,
    baseUrl: preset.baseUrl,
    authMode: preset.keyOptional ? 'none' : 'stored',
    model: firstModel,
    models: preset.models.slice(0, 3).map((m) => m.id),
    maxInputBytes: budget.maxInputBytes,
    maxOutputTokens: budget.maxOutputTokens,
    maxToolCalls: DEFAULT_MAX_TOOL_CALLS,
    maxConcurrency: DEFAULT_MAX_CONCURRENCY,
    timeoutSeconds: DEFAULT_TIMEOUT_SECONDS,
    exclusions: [...exclusions],
    thinking: 'default',
  };
}
