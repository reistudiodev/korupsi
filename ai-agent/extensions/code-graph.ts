/**
 * Korupsi code graph for Pi: one `code_graph` tool that answers where code
 * is defined, who calls it, what it calls and what a change affects, in a
 * few lines with file:line, so the model reads less code to find its way.
 * Runs `korupsi-graph` (ai-agent/tools), which Korupsi puts on Pi's PATH.
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const PARAMS = Type.Object({
  command: Type.Union(
    [Type.Literal("find"), Type.Literal("callers"), Type.Literal("callees"), Type.Literal("tests"), Type.Literal("impact")],
    { description: "find: definitions matching a name · callers/callees: who calls a function / what it calls · tests: tests linked to it · impact: files depending on the given files" },
  ),
  target: Type.String({ description: "A function, type or class name; for impact, file paths separated by spaces" }),
});

export default function (pi: ExtensionAPI) {
  // KORUPSI_GRAPH_FIRST=1: the first model call of each prompt must call
  // code_graph (tool_choice names it); later calls choose freely. Without
  // it the model is free to skip the graph, and models often do.
  if (process.env.KORUPSI_GRAPH_FIRST === "1") {
    let firstCall = false;
    pi.on("agent_start", () => {
      firstCall = true;
    });
    pi.on("before_provider_request", (event) => {
      if (!firstCall) return undefined;
      const payload = event.payload as { tools?: { function?: { name?: string } }[] } | null;
      if (!payload?.tools?.some((t) => t.function?.name === "code_graph")) return undefined;
      firstCall = false;
      return { ...payload, tool_choice: { type: "function", function: { name: "code_graph" } } };
    });
  }

  pi.registerTool({
    name: "code_graph",
    label: "Code graph",
    description: "Locate code without reading files: definitions with file:line ranges, callers, callees, tests and change impact, from the repository's code graph.",
    promptSnippet: "Find definitions, callers, callees, tests and change impact with file:line, without reading files",
    // Pi's own rules suggest bash (rg, find) for searching; these tell the
    // model to look in the graph first.
    promptGuidelines: [
      "To locate code (where a function, type or behavior lives, who calls it, what it calls), call code_graph before grep, rg, find or reading files: start with command \"find\" on the names in the task, then \"callers\"/\"callees\" to follow the path.",
      "After code_graph gives a file:line range, read only that range (read with offset and limit). Fall back to grep only when code_graph returns no results.",
    ],
    parameters: PARAMS,
    async execute(_toolCallId, params, signal) {
      const args = params.command === "impact" ? params.target.split(/\s+/).filter(Boolean) : [params.target];
      const r = await pi.exec("korupsi-graph", [params.command, ...args], { timeout: 120_000, signal });
      if (r.code !== 0) throw new Error((r.stderr || r.stdout || "code graph failed").trim());
      return { content: [{ type: "text", text: r.stdout.trim() || "(no results)" }], details: undefined };
    },
  });
}
