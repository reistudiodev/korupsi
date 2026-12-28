/**
 * Korupsi approval gate for Pi (RPC mode).
 *
 * Asks the Korupsi panel before a tool changes anything. The question goes
 * out as an RPC `select` whose title is `korupsi:approve <json>`, so the
 * panel can draw a proper card (command, diff) instead of plain text.
 *
 * KORUPSI_APPROVAL picks what asks:
 *   ask    edit, write and bash ask (default)
 *   edits  edits apply on their own, bash still asks
 *   auto   nothing asks
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const MARKER = "korupsi:approve ";
const ALLOW = "Allow";
const ALWAYS = "Always Allow";
const DENY = "Deny";

const EDIT_TOOLS = new Set(["edit", "write"]);

export default function (pi: ExtensionAPI) {
	const mode = process.env.KORUPSI_APPROVAL ?? "ask";
	// Tools the user allowed for the rest of this session.
	const always = new Set<string>();

	pi.on("tool_call", async (event, ctx) => {
		const tool = event.toolName;
		const asks = tool === "bash" ? mode !== "auto" : EDIT_TOOLS.has(tool) ? mode === "ask" : false;
		if (!asks || always.has(tool)) return undefined;
		if (!ctx.hasUI) return { block: true, reason: "No one to approve this in Korupsi." };

		const title = MARKER + JSON.stringify({ tool, input: event.input });
		const choice = await ctx.ui.select(title, [ALLOW, ALWAYS, DENY]);
		if (choice === ALWAYS) always.add(tool);
		if (choice === ALLOW || choice === ALWAYS) return undefined;
		return { block: true, reason: "The user declined this in Korupsi." };
	});
}
