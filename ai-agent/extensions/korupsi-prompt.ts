/**
 * Korupsi system-prompt changes for Makelar (Pi, rebranded). Modified by Reistudio.
 *
 * - Identity: Pi's preamble says the model works "inside pi, a coding agent
 *   harness"; it now says Makelar Code, in the Korupsi editor. Pi doesn't let an
 *   extension replace the preamble section, so the rendered prompt is
 *   rewritten instead. The text is fixed, so the cached prefix stays stable.
 * - Shrinks Pi's `docs` section: pointers to Pi's own documentation ("read
 *   only when the user asks about pi itself"). It doesn't help with the
 *   user's code and rides along in every model call (~280 tokens). Pi only
 *   lets an extension replace a section with non-empty text
 *   (system-prompt.ts), so the section stays but says nothing.
 * - Closing summary: some models end a run on a tool call with nothing
 *   said, and the panel then shows only "Done". The prompt asks for a short
 *   summary of what changed, in the user's language, once the work is done.
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const PI_IDENTITY = "You are an expert coding assistant operating inside pi, a coding agent harness.";
const IDENTITY = [
  "You are Makelar Code, an expert coding assistant working inside the Korupsi code editor.",
  "When you finish a task, always end with a short summary for the user, in the language they wrote in:",
  "what you changed (each file and what changed in it), what you ran and its result, and anything left to do.",
  "If you changed nothing, say what you found instead. Never end your turn on a tool call without this summary.",
].join(" ");

export default function (pi: ExtensionAPI) {
  pi.on("before_agent_start", (event) => {
    event.systemPromptOptions.sections.docs = "Not available.";
    return undefined;
  });

  // Registered after the sections change above, so it sees that change rendered.
  pi.on("before_agent_start", (event) => {
    if (!event.systemPrompt.includes(PI_IDENTITY)) return undefined;
    return { systemPrompt: event.systemPrompt.replace(PI_IDENTITY, IDENTITY) };
  });
}
