import type { GlobalConfig } from "@/types/mote";

export interface AsrModelOption {
  id: string;
  label?: string;
}

export interface AsrProviderPreset {
  id: "openai" | "siliconflow" | "groq" | "custom";
  name: string;
  shortName: string;
  baseUrl: string;
  defaultModel: string;
  models: AsrModelOption[];
  requiresApiKey: boolean;
  apiKeyPlaceholder?: string;
  modelPlaceholder?: string;
  baseUrlPlaceholder?: string;
  hint?: string;
}

/**
 * 第三方云端 ASR 服务商预设（OpenAI /audio/transcriptions 兼容协议）
 */
export const ASR_PROVIDER_PRESETS: AsrProviderPreset[] = [
  {
    id: "openai",
    name: "OpenAI",
    shortName: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    defaultModel: "gpt-4o-transcribe",
    models: [
      { id: "gpt-4o-transcribe", label: "gpt-4o-transcribe（推荐 · 高精度）" },
      { id: "gpt-4o-mini-transcribe", label: "gpt-4o-mini-transcribe（低延迟）" },
      { id: "whisper-1", label: "whisper-1（经典通用）" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
    hint: "支持自动标点、专业热词提示与高精度中英混说转写。",
  },
  {
    id: "siliconflow",
    name: "硅基流动 SiliconFlow",
    shortName: "硅基流动",
    baseUrl: "https://api.siliconflow.cn/v1",
    defaultModel: "FunAudioLLM/SenseVoiceSmall",
    models: [
      {
        id: "FunAudioLLM/SenseVoiceSmall",
        label: "FunAudioLLM/SenseVoiceSmall（推荐 · 免费/低价）",
      },
      { id: "TeleAI/TeleSpeechASR", label: "TeleAI/TeleSpeechASR（中文方言增强）" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "sk-...",
    hint: "国内直连低延迟，性价比高，适合日常中文与中英会议转写。",
  },
  {
    id: "groq",
    name: "Groq",
    shortName: "Groq",
    baseUrl: "https://api.groq.com/openai/v1",
    defaultModel: "whisper-large-v3-turbo",
    models: [
      { id: "whisper-large-v3-turbo", label: "whisper-large-v3-turbo（推荐 · 极速）" },
      { id: "whisper-large-v3", label: "whisper-large-v3（多语种高精度）" },
    ],
    requiresApiKey: true,
    apiKeyPlaceholder: "gsk_...",
    hint: "LPU 硬件加速，超快整段重转，英文与跨国会议表现出色。",
  },
  {
    id: "custom",
    name: "自定义 OpenAI 兼容网关",
    shortName: "自定义",
    baseUrl: "",
    defaultModel: "",
    models: [],
    requiresApiKey: false,
    baseUrlPlaceholder: "例如 http://127.0.0.1:8000/v1 或 https://your-gateway/v1",
    modelPlaceholder: "例如 whisper-1 / faster-whisper-large-v3 / funasr",
    apiKeyPlaceholder: "API Key（局域网无鉴权可留空）",
    hint: "兼容自建 FunASR、Faster-Whisper-Server、OneAPI 等标准 /audio/transcriptions 接口。",
  },
];

function normalizeUrl(raw?: string | null): string {
  return (raw ?? "")
    .trim()
    .replace(/\/+$/, "")
    .replace("://localhost:", "://127.0.0.1:")
    .toLowerCase();
}

export function getAsrProviderById(id: string): AsrProviderPreset {
  return (
    ASR_PROVIDER_PRESETS.find((p) => p.id === id) ??
    ASR_PROVIDER_PRESETS[ASR_PROVIDER_PRESETS.length - 1]
  );
}

export function detectAsrProviderId(baseUrl?: string | null): AsrProviderPreset["id"] {
  const norm = normalizeUrl(baseUrl);
  if (!norm) return "openai";
  for (const preset of ASR_PROVIDER_PRESETS) {
    if (!preset.baseUrl) continue;
    const presetNorm = normalizeUrl(preset.baseUrl);
    if (norm === presetNorm) {
      return preset.id;
    }
    if (preset.id === "openai" && norm === "https://api.openai.com") {
      return "openai";
    }
    if (preset.id === "siliconflow" && norm === "https://api.siliconflow.cn") {
      return "siliconflow";
    }
    if (preset.id === "groq" && norm === "https://api.groq.com/openai") {
      return "groq";
    }
  }
  return "custom";
}

export function hasRemoteAsrConfig(cfg?: GlobalConfig | null): boolean {
  if (!cfg) return false;
  return Boolean(cfg.asr_api_base_url?.trim() && cfg.asr_api_model?.trim());
}
