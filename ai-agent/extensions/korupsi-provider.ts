/**
 * Dynamic provider adapter for Makelar (Pi).
 *
 * Automatically routes custom BASE_URL and API_KEY configurations to either:
 * 1. OpenAI-compatible protocol (`openai-completions` API /v1/chat/completions)
 *    Used by: OpenAI, DeepSeek, BytePlus Ark, vLLM, Ollama, Groq, OpenRouter, Together, etc.
 * 2. Anthropic protocol (`anthropic-messages` API /v1/messages)
 *    Used by: Anthropic Claude, Claude Code, MiniMax, Bedrock proxies, etc.
 */

export default function (pi: any) {
	const apiType = (process.env.KORUPSI_API_TYPE || "").toLowerCase();
	const openAiBase = process.env.OPENAI_BASE_URL;
	const anthropicBase = process.env.ANTHROPIC_BASE_URL;
	const deepseekBase = process.env.DEEPSEEK_BASE_URL;
	const modelId = process.env.KORUPSI_MODEL;

	// 1. Anthropic protocol / response format (Messages API: /v1/messages)
	if (anthropicBase || apiType === "anthropic") {
		const config: any = {
			api: "anthropic-messages",
		};
		if (anthropicBase) config.baseUrl = anthropicBase;
		if (process.env.ANTHROPIC_API_KEY) config.apiKey = process.env.ANTHROPIC_API_KEY;
		if (modelId) {
			config.models = [
				{
					id: modelId,
					name: modelId,
					reasoning: false,
					input: ["text", "image"],
					contextWindow: 200000,
					maxTokens: 8192,
					cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
				},
			];
		}
		try {
			pi.registerProvider("anthropic", config);
		} catch (_) {}
	}

	// 2. OpenAI protocol / response format (Chat Completions: /v1/chat/completions)
	if (openAiBase || apiType === "openai" || apiType === "chat") {
		const config: any = {
			api: "openai-completions",
		};
		if (openAiBase) config.baseUrl = openAiBase;
		if (process.env.OPENAI_API_KEY) config.apiKey = process.env.OPENAI_API_KEY;
		if (modelId) {
			config.models = [
				{
					id: modelId,
					name: modelId,
					reasoning: false,
					input: ["text", "image"],
					contextWindow: 128000,
					maxTokens: 8192,
					cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
				},
			];
		}
		try {
			pi.registerProvider("openai", config);
		} catch (_) {}
	}

	// 3. DeepSeek base URL override if specifically configured
	if (deepseekBase) {
		try {
			pi.registerProvider("deepseek", { baseUrl: deepseekBase });
		} catch (_) {}
	}
}
