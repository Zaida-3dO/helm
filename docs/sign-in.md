# How a Claude sign-in or a model key reaches a chat

The rules are in `CLAUDE.md` (hard rule 1). This is the hand-over in full.

## The saved sign-in token

The user may save a long-lived token made with `claude setup-token` in Helm, which keeps it sealed in its own credential
store. The host hands it to a worker or helper in `HELM_CLAUDE_TOKEN`; that process removes it from its own environment once
read and sets `CLAUDE_CODE_OAUTH_TOKEN` on the claude child only.

- **Who receives it:** the worker or helper that launches claude, and that claude child with everything the child starts. Its
  hooks, its Bash commands and, with tools set to Full, its own native MCP servers all inherit the child's environment.
- **Small jobs too:** a helper that asks Claude for one answer (a title, a word looked up in a Claude chat, what was typed there in
  Spanish) is launched the same way, with no tools, settings or history. A job that names a local server never gets the token.
- **Who never does:** Helm's own MCP client and the servers it starts (`HELM_CLAUDE_TOKEN` is stripped from them), a chat on a
  local model, an API-key launch, any command line or log line, and the usage meter.

## A local model server

A chat that runs on a local model server configured in Helm on this machine gets that server's loopback address (plain http to
`127.0.0.1`, `localhost` or `::1`; anything else is refused) as the base URL and that server's own key as the token, handed
over in `HELM_LOCAL_MODEL_KEY` and removed from the worker's environment once read. It never gets the user's sign-in, the
saved sign-in token or an Anthropic key, and the key is never logged.

The claude child holds that key as `ANTHROPIC_AUTH_TOKEN`, so its hooks, its Bash commands and (with tools set to Full) its own
native MCP servers inherit it; Helm's own MCP client never passes it on. It is only ever the key to a server on this machine.

## A pay-as-you-go model

A chat on a pay-as-you-go text model talks to a small relay inside Helm (`host/crates/paid/src/relay.rs`), never to the service
itself. The worker is launched as for a local server: the relay's loopback address as the base URL and a token of the relay's
own as the key, in `HELM_LOCAL_MODEL_KEY`. The chat gets no Anthropic credential of any kind.

- **The service's key** (OpenRouter's; fal.ai's for clips and pictures) is typed in Settings, sealed in the credential store and
  read only in the host, to build a request's header. No worker, claude child, tool answer, event or log line ever holds it.
- **The relay's token** is good for one chat on one model. It stops working when the chat is launched again, moved to another
  model, archived or deleted, and all of them end with Helm. It is not written anywhere.
- **What inherits it:** the claude child and everything it starts, its Bash commands included. They could ask the relay for
  answers of their own, on that model only and within the user's monthly limit, which the relay checks before it sends anything.
