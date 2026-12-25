import type { Json } from "../../protocol/types.ts";

// A sub-agent sees none of the chat's own instructions, its rules included. The rules marked for
// helpers come with the launch as one text, and Claude Code puts what this hook answers in front
// of the sub-agent's first request, for one that runs in the background too.

export const HELPER_RULES_HOOK_ID = "helm-helper-rules";

/** The SubagentStart registration: every kind of sub-agent. */
export function helperRulesHook(): Json {
  return { hookCallbackIds: [HELPER_RULES_HOOK_ID] };
}

/** The hook's answer. */
export function helperRulesReply(rules: string | undefined): Json {
  return rules ? { hookSpecificOutput: { hookEventName: "SubagentStart", additionalContext: rules } } : {};
}
