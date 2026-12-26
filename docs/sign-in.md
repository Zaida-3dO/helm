# How a Claude sign-in or a model key reaches a chat

The rules are in `CLAUDE.md` (hard rule 1). This is the hand-over in full.

## The saved sign-in token

The user may save a long-lived token made with `claude setup-token` in Helm, which keeps it sealed in its own credential
store. The host hands it to a worker or helper in `HELM_CLAUDE_TOKEN`; that process removes it from its own environment once
read and sets `CLAUDE_CODE_OAUTH_TOKEN` on the claude child only.

- **Who receives it:** the worker or helper that launches claude, and that claude child with everything the child starts. Its
  hooks, its Bash commands and, with tools set to Full, its own native MCP servers all inherit the child's environment.
- **Who never does:** Helm's own MCP client and the servers it starts (`HELM_CLAUDE_TOKEN` is stripped from them), a chat on a
  local model, an API-key launch, any command line or log line, and the usage meter.

## A local model server

A chat that runs on a local model server configured in Helm on this machine gets that server's loopback address (plain http to
`127.0.0.1`, `localhost` or `::1`; anything else is refused) as the base URL and that server's own key as the token, handed
over in `HELM_LOCAL_MODEL_KEY` and removed from the worker's environment once read. It never gets the user's sign-in, the
saved sign-in token or an Anthropic key, and the key is never logged.

The claude child holds that key as `ANTHROPIC_AUTH_TOKEN`, so its hooks, its Bash commands and (with tools set to Full) its own
native MCP servers inherit it; Helm's own MCP client never passes it on. It is only ever the key to a server on this machine.
