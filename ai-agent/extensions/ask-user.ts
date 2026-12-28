/**
 * Korupsi ask-user tool for Pi (RPC mode).
 *
 * Lets the model stop and ask the user a question, with options, at any
 * point in a task (scope of a feature, a choice between designs, before
 * something irreversible), then carry on in the same turn with the answer.
 *
 * The question goes out as an RPC `select` whose title is
 * `korupsi:ask <json>`, so the Korupsi panel can draw a proper card
 * (descriptions, checkboxes for multi-select, a field for a custom answer).
 * The panel answers with JSON: {"answers": [...], "custom": "..."}.
 *
 * Shaped after @dkmnx/pi-clarify (MIT): one model-only tool, options plus
 * a custom answer, a dismissed question stops the run instead of guessing,
 * and a `~` prefix skips questions for one message.
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const MARKER = "korupsi:ask ";

const PARAMS = Type.Object({
  question: Type.String({ description: "One clear question, in the user's language" }),
  options: Type.Optional(
    Type.Array(
      Type.Object({
        label: Type.String({ description: "Short answer the user can pick" }),
        description: Type.Optional(Type.String({ description: "What picking it means, in one line" })),
      }),
      { description: "2–4 concrete choices. Leave out for an open question." },
    ),
  ),
  multiSelect: Type.Optional(Type.Boolean({ description: "The user may pick several options" })),
  allowCustom: Type.Optional(Type.Boolean({ description: "Offer a field for the user's own answer (default true)" })),
});

type Answer = { answers?: string[]; custom?: string };

function reply(text: string, details: Record<string, unknown>) {
  return { content: [{ type: "text" as const, text }], details };
}

/** "~ do it" skips questions for that message; "~/path" is a path, not the marker. */
function skipsQuestions(text: string): boolean {
  const t = text.trimStart();
  return t.startsWith("~") && !/^~\w*[\\/]/.test(t);
}

export default function (pi: ExtensionAPI) {
  let skipThisMessage = false;

  pi.on("input", async (event) => {
    if (event.source === "extension") return { action: "continue" };
    // A queued message (sent while Pi works) doesn't start a turn of its own.
    if (event.streamingBehavior !== undefined) return { action: "continue" };
    skipThisMessage = skipsQuestions(event.text);
    if (!skipThisMessage) return { action: "continue" };
    return { action: "transform", text: event.text.trimStart().slice(1).trimStart() };
  });

  pi.registerTool({
    name: "ask_user",
    label: "Ask the user",
    description:
      "Ask the user a question and wait for the answer: pick from options (one or several) or type their own. Use for decisions only the user can make.",
    promptSnippet: "Ask the user a question with options and wait for the answer",
    promptGuidelines: [
      "Use ask_user when a decision belongs to the user and the code cannot answer it: the scope of a feature, a choice between reasonable designs, or before an irreversible or destructive step. Offer 2–4 concrete options with a one-line description each.",
      "Do not ask about what you can find out by reading the code or running commands, and do not ask to confirm routine edits. Ask with ask_user, not in your reply text, and ask once with everything you need rather than one question per turn.",
    ],
    // The model asks; other tools must not open a blocking dialog through it.
    exposure: "model-only",
    parameters: PARAMS,
    async execute(_toolCallId, params, signal, _onUpdate, ctx) {
      if (skipThisMessage) {
        return reply("The user asked not to be asked questions for this message. Decide yourself and state your assumptions.", { skipped: true });
      }
      if (!ctx.hasUI) {
        return reply("No one is available to answer. Decide yourself and state your assumptions.", { noUI: true });
      }
      const options = params.options ?? [];
      const payload = {
        question: params.question,
        options,
        multiSelect: params.multiSelect ?? false,
        allowCustom: params.allowCustom ?? true,
      };
      const raw = await ctx.ui.select(MARKER + JSON.stringify(payload), options.map((o) => o.label), signal ? { signal } : undefined);
      if (raw === undefined) {
        // Dismissed: stop rather than guess what the user wanted.
        ctx.abort();
        return reply("The user dismissed the question.", { dismissed: true });
      }
      let answer: Answer;
      try {
        answer = JSON.parse(raw) as Answer;
      } catch {
        answer = { answers: [raw] };
      }
      const parts = [...(answer.answers ?? [])];
      if (answer.custom?.trim()) parts.push(answer.custom.trim());
      if (parts.length === 0) {
        ctx.abort();
        return reply("The user gave no answer.", { dismissed: true });
      }
      return reply(`User answered: ${parts.join("; ")}`, { answers: answer.answers ?? [], custom: answer.custom ?? null });
    },
  });
}
