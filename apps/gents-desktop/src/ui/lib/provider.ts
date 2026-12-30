const CLAUDE = "/logos/claude.svg";

export function providerLogo(
  kind: string | null | undefined,
  endpoint?: string | null,
) {
  switch (kind) {
    case "ChatGptCodex":
      return "/logos/codex.svg";
    case "XaiGrokOAuth":
      return "/logos/grok.svg";
    case "OpenRouter":
      return "/logos/openrouter.svg";
    case "ClaudeCliSubscription":
    case "AnthropicApiKey":
    case "AnthropicCompatible":
      return CLAUDE;
    default: {
      const url = endpoint ?? "";
      if (/openai\.com/i.test(url)) return "/logos/openai.svg";
      if (/ollama/i.test(url)) return "/logos/ollama.svg";
      return null;
    }
  }
}

/** A model's name beside its provider's logo: Claude's logo says "Claude"
    already. Behind any other logo the name says it. */
export function nameBesideLogo(
  name: string,
  provider: { kind: string | null; endpoint: string | null } | null,
) {
  return provider && providerLogo(provider.kind, provider.endpoint) === CLAUDE
    ? name.replace(/^Claude (?=\S)/, "")
    : name;
}
