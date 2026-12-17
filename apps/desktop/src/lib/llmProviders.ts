export type LlmProviderGroup = "offline" | "cloud" | "local" | "custom";

export interface LlmModelOption {
  id: string;
  label?: string;
}

export interface LlmProviderPreset {
  id: string;
  name: string;
  group: LlmProviderGroup;
  baseUrl: string;
  defaultModel: string;
  models: LlmModelOption[];
  requiresApiKey: boolean;
  apiKeyPlaceholder?: string;
  modelPlaceholder?: string;
  baseUrlPlaceholder?: string;
}

export const LLM_PROVIDER_PRESETS: LlmProviderPreset[] = [
  {
    id: "none",
    name: "纯本地（不配置 LLM）",
    group: "offline",
    baseUrl: "",
    defaultModel: "",
    models: [],
    requiresApiKey: false,
  },
  // 常用云端服务商
  {
    id: "deepseek",
    name: "DeepSeek",
    group: "cloud",
    baseUrl: "https://api.deepseek.com/v1",
    defaultModel: "deepseek-chat",
    models: [
      { id: "deepseek-chat", label: "deepseek-chat（推荐）" },
      { id: "deepseek-reasoner", label: "deepseek-reasoner" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
  },
  {
    id: "openai",
    name: "OpenAI",
    group: "cloud",
    baseUrl: "https://api.openai.com/v1",
    defaultModel: "gpt-4o-mini",
    models: [
      { id: "gpt-4o-mini", label: "gpt-4o-mini（推荐）" },
      { id: "gpt-4.1-mini", label: "gpt-4.1-mini" },
      { id: "gpt-4.1", label: "gpt-4.1" },
      { id: "gpt-4o", label: "gpt-4o" },
      { id: "o4-mini", label: "o4-mini" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
  },
  {
    id: "anthropic",
    name: "Anthropic (Claude)",
    group: "cloud",
    baseUrl: "https://api.anthropic.com/v1",
    defaultModel: "claude-3-5-haiku-latest",
    models: [
      { id: "claude-3-5-haiku-latest", label: "claude-3-5-haiku-latest（推荐）" },
      { id: "claude-sonnet-4-20250514", label: "claude-sonnet-4-20250514" },
      { id: "claude-3-7-sonnet-latest", label: "claude-3-7-sonnet-latest" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-ant-...",
  },
  {
    id: "gemini",
    name: "Google Gemini",
    group: "cloud",
    baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
    defaultModel: "gemini-2.5-flash",
    models: [
      { id: "gemini-2.5-flash", label: "gemini-2.5-flash（推荐）" },
      { id: "gemini-2.5-pro", label: "gemini-2.5-pro" },
      { id: "gemini-2.0-flash", label: "gemini-2.0-flash" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "AIza...",
  },
  {
    id: "qwen",
    name: "通义千问（阿里云百炼）",
    group: "cloud",
    baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1",
    defaultModel: "qwen-plus",
    models: [
      { id: "qwen-plus", label: "qwen-plus（推荐）" },
      { id: "qwen-turbo", label: "qwen-turbo" },
      { id: "qwen-max", label: "qwen-max" },
      { id: "qwen3-32b", label: "qwen3-32b" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
  },
  {
    id: "zhipu",
    name: "智谱 GLM",
    group: "cloud",
    baseUrl: "https://open.bigmodel.cn/api/paas/v4",
    defaultModel: "glm-4-flash",
    models: [
      { id: "glm-4-flash", label: "glm-4-flash（推荐）" },
      { id: "glm-4-air", label: "glm-4-air" },
      { id: "glm-4-plus", label: "glm-4-plus" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "API Key",
  },
  {
    id: "moonshot",
    name: "Kimi（月之暗面）",
    group: "cloud",
    baseUrl: "https://api.moonshot.cn/v1",
    defaultModel: "moonshot-v1-8k",
    models: [
      { id: "moonshot-v1-8k", label: "moonshot-v1-8k（推荐）" },
      { id: "kimi-k2-0711-preview", label: "kimi-k2-0711-preview" },
      { id: "moonshot-v1-32k", label: "moonshot-v1-32k" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
  },
  {
    id: "volcengine",
    name: "豆包（火山方舟）",
    group: "cloud",
    baseUrl: "https://ark.cn-beijing.volces.com/api/v3",
    defaultModel: "doubao-1-5-lite-32k-250115",
    models: [
      { id: "doubao-1-5-lite-32k-250115", label: "doubao-1-5-lite-32k" },
      { id: "doubao-1-5-pro-32k-250115", label: "doubao-1-5-pro-32k" },
      { id: "deepseek-v3-250324", label: "deepseek-v3-250324" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "ARK API Key",
    modelPlaceholder: "模型 ID 或接入点 ep-...",
  },
  {
    id: "siliconflow",
    name: "硅基流动（SiliconFlow）",
    group: "cloud",
    baseUrl: "https://api.siliconflow.cn/v1",
    defaultModel: "Qwen/Qwen2.5-7B-Instruct",
    models: [
      { id: "Qwen/Qwen2.5-7B-Instruct", label: "Qwen2.5-7B-Instruct（推荐）" },
      { id: "deepseek-ai/DeepSeek-V3", label: "DeepSeek-V3" },
      { id: "THUDM/GLM-4-9B-0414", label: "GLM-4-9B-0414" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    group: "cloud",
    baseUrl: "https://openrouter.ai/api/v1",
    defaultModel: "openai/gpt-4o-mini",
    models: [
      { id: "openai/gpt-4o-mini", label: "openai/gpt-4o-mini（推荐）" },
      { id: "anthropic/claude-sonnet-4", label: "anthropic/claude-sonnet-4" },
      { id: "google/gemini-2.5-flash", label: "google/gemini-2.5-flash" },
      { id: "deepseek/deepseek-chat-v3-0324", label: "deepseek-chat-v3" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-or-...",
  },
  // 本机模型
  {
    id: "ollama",
    name: "Ollama（本机）",
    group: "local",
    baseUrl: "http://127.0.0.1:11434/v1",
    defaultModel: "qwen2.5:7b",
    models: [
      { id: "qwen2.5:7b", label: "qwen2.5:7b" },
      { id: "qwen3:8b", label: "qwen3:8b" },
      { id: "deepseek-r1:8b", label: "deepseek-r1:8b" },
      { id: "llama3.2:latest", label: "llama3.2:latest" },
    ],
    requiresApiKey: false,
    modelPlaceholder: "例如 qwen2.5:7b",
  },
  {
    id: "lmstudio",
    name: "LM Studio（本机）",
    group: "local",
    baseUrl: "http://127.0.0.1:1234/v1",
    defaultModel: "local-model",
    models: [{ id: "local-model", label: "local-model" }],
    requiresApiKey: false,
    modelPlaceholder: "点击右侧刷新自动读取本机模型",
  },
  // 第三方 / 自定义
  {
    id: "custom",
    name: "第三方 / 自定义（OpenAI 兼容）",
    group: "custom",
    baseUrl: "",
    defaultModel: "",
    models: [],
    requiresApiKey: true,
    baseUrlPlaceholder: "https://your-gateway.example.com/v1",
    modelPlaceholder: "输入模型 ID",
    apiKeyPlaceholder: "API Key（无鉴权可留空）",
  },
];

function normalizeUrl(raw?: string | null): string {
  return (raw ?? "")
    .trim()
    .replace(/\/+$/, "")
    .replace("://localhost:", "://127.0.0.1:")
    .toLowerCase();
}

export function getLlmProviderById(id: string): LlmProviderPreset {
  return (
    LLM_PROVIDER_PRESETS.find((p) => p.id === id) ??
    LLM_PROVIDER_PRESETS[LLM_PROVIDER_PRESETS.length - 1]
  );
}

export function detectLlmProviderId(
  baseUrl?: string | null,
  model?: string | null,
): string {
  const normUrl = normalizeUrl(baseUrl);
  const normModel = (model ?? "").trim();
  if (!normUrl && !normModel) {
    return "none";
  }
  for (const preset of LLM_PROVIDER_PRESETS) {
    if (!preset.baseUrl) continue;
    const presetNorm = normalizeUrl(preset.baseUrl);
    if (normUrl === presetNorm) {
      return preset.id;
    }
    // 兼容用户填了不带 /v1 的域名或 Ollama /api
    if (
      preset.id === "ollama" &&
      (normUrl === "http://127.0.0.1:11434" || normUrl === "http://127.0.0.1:11434/api")
    ) {
      return "ollama";
    }
    if (preset.id === "deepseek" && normUrl === "https://api.deepseek.com") {
      return "deepseek";
    }
    if (preset.id === "anthropic" && normUrl === "https://api.anthropic.com") {
      return "anthropic";
    }
  }
  return "custom";
}
