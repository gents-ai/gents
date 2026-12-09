import type {
  InferenceAuthMethod,
  InferenceProviderId,
} from "@source-inc/gents-desktop-client";
import { PROVIDER_CREDENTIAL_KIND, type OauthProvider } from "@/lib/providerLogin";

export const isSubscriptionKind = (kind: string) =>
  kind === "ChatGptCodex" ||
  kind === "XaiGrokOAuth" ||
  kind === "GoogleAiUltra" ||
  kind === "ClaudeCliSubscription";

export const healthy = (status: string | null) =>
  status === "healthy" || status === "ok";

export const KINDS = [
  { value: "OpenAiCompatible", label: "OpenAI compatible" },
  { value: "OpenRouter", label: "OpenRouter" },
  { value: "ChatGptCodex", label: "ChatGPT / Codex (subscription)" },
  { value: "XaiGrokOAuth", label: "Grok (subscription)" },
  { value: "GoogleAiUltra", label: "Google AI Ultra (subscription)" },
  { value: "ClaudeCliSubscription", label: "Anthropic / Claude (subscription)" },
  { value: "AnthropicApiKey", label: "Anthropic API key" },
  { value: "AnthropicCompatible", label: "Anthropic compatible" },
];

export const SUBSCRIPTION: Record<
  string,
  {
    provider: string;
    providerId: InferenceProviderId;
    authMethod: InferenceAuthMethod;
    title: string;
    note: string;
    login: OauthProvider;
  }
> = {
  ChatGptCodex: {
    provider: PROVIDER_CREDENTIAL_KIND.openai,
    providerId: "openai",
    authMethod: "chat_gpt_oauth",
    title: "ChatGPT / Codex",
    note: "Use an eligible ChatGPT subscription for Codex inference.",
    login: "openai",
  },
  XaiGrokOAuth: {
    provider: PROVIDER_CREDENTIAL_KIND.grok,
    providerId: "grok",
    authMethod: "grok_oauth",
    title: "Grok / xAI",
    note: "Use SuperGrok or an eligible X Premium+ subscription.",
    login: "grok",
  },
  GoogleAiUltra: {
    provider: PROVIDER_CREDENTIAL_KIND.google,
    providerId: "google",
    authMethod: "google_ai_ultra_oauth",
    title: "Google AI Ultra",
    note: "Use Gemini 4 models on your personal Google AI Ultra plan.",
    login: "google",
  },
  ClaudeCliSubscription: {
    provider: PROVIDER_CREDENTIAL_KIND.anthropic,
    providerId: "anthropic",
    authMethod: "claude_oauth",
    title: "Anthropic / Claude",
    note: "Use a Claude Pro or Max subscription.",
    login: "anthropic",
  },
};
