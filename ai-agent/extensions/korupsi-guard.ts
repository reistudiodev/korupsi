/**
 * Korupsi runaway guard for Pi.
 *
 * Every KORUPSI_GUARD_TOOL_CALLS tool calls (default 50) within one user
 * request, Pi stops and asks whether to keep going. Measured on 280
 * benchmark runs: normal runs used at most 38 tool calls, the two that ran
 * away used 200 and 319 (one cost 50x a normal task) and still failed.
 * No answer (or no one to ask, as in a benchmark) stops the run.
 *
 * Pi's bash tool has no timeout of its own, so a command that never ends
 * (a test stuck in an infinite loop after a bad fix) hangs the whole run.
 * Bash calls without a timeout get KORUPSI_BASH_TIMEOUT seconds (default
 * 120). Left alone, the model reads a timeout as a slow build and retries
 * with a longer one, so the result also says the code may be stuck.
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  const limit = Math.max(1, Number(process.env.KORUPSI_GUARD_TOOL_CALLS) || 50);
  const bashTimeout = Math.max(1, Number(process.env.KORUPSI_BASH_TIMEOUT) || 120);
  let calls = 0;
  let nextCheck = limit;

  // A new user request starts a fresh count; follow-up turns of the same
  // request (tool results, retries) keep counting.
  pi.on("before_agent_start", (event) => {
    if (event.messageType === "user") {
      calls = 0;
      nextCheck = limit;
    }
    return undefined;
  });

  pi.on("tool_result", (event) => {
    if (event.toolName !== "bash") return undefined;
    const last = event.content.at(-1);
    if (last?.type !== "text" || !/Command timed out after \d+ seconds\s*$/.test(last.text)) return undefined;
    const hint =
      "\n\nA command that hangs right after an edit usually means that edit made the code loop forever (or wait for input). Check the change before retrying; ask for a longer timeout only if this is a build or test known to be slow.";
    return { content: [...event.content.slice(0, -1), { ...last, text: last.text + hint }] };
  });

  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName === "bash" && event.input.timeout === undefined) {
      event.input.timeout = bashTimeout;
    }
    calls += 1;
    if (calls < nextCheck) return undefined;
    const keepGoing =
      ctx.hasUI &&
      (await ctx.ui.confirm(
        `Makelar Code has used ${calls} tools on this request. Keep going?`,
        "It may be going in circles. Continue to let it work, or stop and give it more direction.",
      ));
    if (keepGoing) {
      nextCheck += limit;
      return undefined;
    }
    ctx.abort();
    return { block: true, reason: `Stopped after ${calls} tool calls: the user chose not to continue.` };
  });
}
