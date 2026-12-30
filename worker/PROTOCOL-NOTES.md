# Worker protocol notes

How the chat worker (`worker/src`) talks to the host over stdio and drives Claude Code: the line
shapes, the choices behind them, and what was observed of the real CLI.

## Launch and framing

- **Launcher:** `node worker/src/main.ts <launch.json>`. TypeScript with erasable syntax only, run
  directly by Node (no build step). The worker keeps `worker/src/<area>/` subfolders, so the host
  stages the whole `src` tree into the per-chat folder rather than flattening it.
- **`launch.json` fields:** `chatId` (required), `harness` (`"claude"` or absent),
  `cwd`, `claude {command?, commandArgs?, model?, effort?, skipPermissions?, apiKeyMode?,
  resumeSessionId?, appendSystemPrompt?, settings?, settingSources?, extraArgs?}`, and a test-only
  `limits {maxRecordBytes, promptAckMs, stopSettleMs, controlTimeoutMs, shutdownGraceMs}`. A launch
  that cannot be read or has no `chatId` gets one `worker_error` and exit code 2.
- **Record limit:** 96 MiB both ways. One `LineReader` is
  shared by the host side and the claude side and reports three faults: `too_long` (limit passed
  before a newline), `truncated` (stream ended mid-line) and `bad_json` (complete line that is not
  a JSON object). Any fault fails the run: a `worker_error`, then exit 1. Blank lines are ignored
  and a trailing `\r` is tolerated.
- **stderr:** diagnostics only, and the worker stops writing after 16 KiB of its own output.
- **Exit codes:** 0 after `shutdown` or the host closing stdin; 1 after a fatal error; 2 for a bad
  launch description.

## Commands

| Command | Our shape and answer |
|---|---|
| `get_state` | `{id}`. Answered once the CLI's `initialize` control request has been acknowledged. `data`: `{harness, executable, executableSource, model, effort, models:[{id,name,description}]}`. Local ready timeout: the control timeout, 60 s. |
| `prompt` | `{id, submissionId (UUID, required), text, images?:[{data (base64), mimeType}], streamingBehavior?, priority?, again?}`. Refused before `get_state` has been answered. Text over 2 MiB (UTF-8 bytes) is refused. `data` on success: `{submissionId, state:"accepted"}`. |
| `steer` | Same fields as `prompt`; treated as a prompt with `streamingBehavior: "steer"`. Claude queues it natively and merges it after running tool calls. |
| `abort` | `{id?}`. The worker always interrupts. `data.state` is `"idle"` (nothing to stop) or `"stopping"`. (Older host builds also sent `continueQueue`/`userOnly`; the worker ignores and does not echo them.) |
| `set_model` | `{id, model}`. `data: {model, applies:"next_step"}`: sent to Claude Code at once, also during a turn (see "Model and effort" below). |
| `set_thinking_level` | `{id, level}`; `level` is one of `low medium high xhigh max`. `data: {effort, applies}`: `next_step`, or `next_turn` for a local chat during a turn (its thinking budget waits for the next turn). |
| `extension_ui_response` | `{id, value?, confirmed?, cancelled?, goto?}`; no response. An unknown or stale `id` is ignored. |
| `shutdown` | No id. Interrupts a running turn, closes the CLI's stdin, waits up to 3 s, then kills the tree. |
| `compact`, `deliver_now`, `stop_tool`, `withdraw` | See "Delivery, steering and tool control" below. |

Every command carrying an `id` gets exactly one `response`; a second answer for the same id is
suppressed in `HostChannel` and logged to stderr.

## Events

| Event | Fields |
|---|---|
| `agent_start` | — |
| `message_start` | `message {id, role, content:[], model?}` |
| `message_update` | `messageId, index, delta {type: text_delta \| thinking_delta \| toolcall_delta, text}` |
| `message_end` | `message {id, role, content, model?, stopReason?, usage?, status: complete \| error \| interrupted, errorMessage?, submissionId? (user rows)}`; `usage` is the request's own, in the API's spelling (`input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`): input and cache counts from `message_start`, the output count from `message_delta` |
| `tool_execution_start` | `toolCallId, toolName, args` |
| `tool_execution_end` | `toolCallId, toolName, result {text, content?, images?}, isError`. `images` is `[{mimeType, data}]` (base64): the pictures a tool result carried, at most 6, none over 25 MB decoded; absent when there are none. The host keeps them as the chat's own images on the tool row |
| `usage` | `inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, costUsd, durationMs, numTurns, running?`. The token counts are the result line's `usage`: this turn's main conversation only. `costUsd` is `total_cost_usd`, a running total for the whole process. `running {inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, costUsd}` is the process's running totals, subagents included (`total_cost_usd` and the sum of `modelUsage`); a resumed session starts from its saved totals, and a `/clear` starts them over. The host records each turn's share of them. `contextWindow?` is the window Claude Code reports for the model the main conversation last ran on (its `modelUsage` entry, matched by name or `canonicalModel`) |
| `auto_retry_start` | `attempt, maxAttempts, delayMs, errorStatus, errorMessage, waiting:false` |
| `auto_retry_end` | `state: recovered \| retried \| cancelled \| failed, attempt` |
| `agent_settled` | `outcome: complete \| error \| stopped \| interrupted, error?, sessionId?` |
| `extension_ui_request` | `id, method: select \| confirm \| input \| editor \| dismiss, attention?, title?, header?, message?, context?, options?, optionDescriptions?, allowOther?, secret?, step?, steps?, answer?, prefill?`; `step` is **0-based**; a dismissal carries `remaining`. |
| `permission_mode` | `mode` (from the CLI's init/status records) |
| `native_session` | `sessionId`, emitted whenever the CLI's session id is first seen or changes (the host needs it to resume) |
| `compaction_end` | `trigger`; after a `compact` command it also carries `ok` (`false` when the turn ended without a compaction boundary) |
| `notice` | `text`; `modelError` when it says that a model picked while a Stop settled was refused |
| `worker_error` | `error` |

Content blocks: `{type:"text",text}`, `{type:"thinking",thinking}`,
`{type:"toolCall",id,name,arguments}`, `{type:"image",mimeType?}`.

User rows: when Claude reads a submission (delivery: lifecycle `started`, or the echo) the worker
emits `message_start` and `message_end` for it (role `user`, id = submission id); see "Delivery,
steering and tool control" for why it is delivery and not the acknowledgement.

## Claude Code driver

- **Flags:** `-p`, stream-json in and out, `--verbose`, `--include-partial-messages`,
  `--replay-user-messages`, `--permission-prompt-tool stdio`, `--setting-sources user,project,local`
  (`claude.settingSources` overrides it: a chat for someone other than the PC's own person gets
  `project,local`), `--model`, `--effort` (omitted for Haiku before generation 5), and when asked
  `--permission-mode bypassPermissions`, `--resume`, `--append-system-prompt-file` (the whole
  appended prompt goes into `system-append.md` beside launch.json on any CLI that takes the flag —
  2.1.0 or newer, or a version that cannot be read; older CLIs get `--append-system-prompt` with
  the text inline, up to 24,000 characters), `--settings`,
  `--plugin-dir` (once per entry of `claude.pluginDirs`) and `--agents` (`claude.agentsFile`).
- **Submission ack:** the CLI echoes each user message (with our uuid) because of
  `--replay-user-messages`; that echo is the acknowledgement. No echo within 30 s: the prompt is
  answered `{success:false, uncertain:true}` and never written again. A repeated `prompt` with a
  submission id the worker has already seen returns the first answer and writes nothing, unless
  Claude dropped it unread or the prompt says `again: true` (Claude read it, but the turn it opened
  never answered it). Either goes out under a fresh uuid, and events still name the submission id.
- **Model and effort:** the worker sends `set_model` or `apply_flag_settings {effortLevel}`
  (`set_max_thinking_tokens` on a local chat) at once, idle or in the middle of a turn, and answers
  once the CLI acknowledges (10 s limit) with `applies:"next_step"`. Claude Code reads the model and
  the effort afresh for every model request, so the step after the tool calls now running uses
  them, and so does every message still waiting. A local chat's thinking budget is the exception:
  a turn keeps the budget it started with, so that answer says `next_turn`, and the host carries a
  running local turn over into a new one at its next step. Only while a Stop settles is a change
  kept and sent just before the next prompt. Effort for a Haiku before generation 5 is remembered but not sent;
  a later move to a model that takes effort sends it along with the model. What the live smoke test
  checked: "Model and effort changes during a turn" below.
- **Stop:** `abort` sends an `interrupt` control request. A `result` that follows a stop settles
  as `stopped`, even when the CLI labels it an error. If no `result`
  arrives within 30 s the worker kills the CLI's process tree, settles the run as `interrupted`,
  emits `worker_error` and exits (the host's 60 s deadline stays the outer bound). **Stop turn** on
  an approval denies with `interrupt:true` and is treated as a user Stop.
- **Crash:** the CLI closing unexpectedly ends any open message as `interrupted`, ends open tool
  calls with an error, settles a running turn as `interrupted`, answers any unacknowledged prompt
  as uncertain, emits `worker_error` and exits 1.
- **Subagent traffic** (records with `parent_tool_use_id`) never reaches the parent transcript; it
  feeds the subagent events instead (see "Native subagents").
- **Retry:** `system/api_retry` records start a retry. A later message start ends it `recovered`;
  another retry ends the earlier one `retried`; an error result ends it `failed`; a stop ends it
  `cancelled`. A failed request shows up as a synthetic assistant message, projected as an
  `error` row.
- **Other CLI control requests:** `hook_callback` goes to the hooks below,
  the rule-notes hook (see "Rule notes") or the shell hooks (see "Long commands") when its
  callback id is the one registered in `initialize` (see "Delivery, steering and tool control"),
  and is answered empty otherwise; `elicitation` declined; anything else answered with an error.

## Interactions

- **Approvals** (`can_use_tool`): options `Allow once`, `Allow for this session` (only when the CLI
  sent permission suggestions; the suggestions come back with `destination:"session"`, so no
  settings file is written), `Deny`, `Stop turn`. If the context rows add up to more than 64 KiB,
  only `Deny` and `Stop turn` are offered and each row is cut to 4 KiB for display. An answer that
  was not offered counts as `Deny`.
- **Skip permission prompts** (`skipPermissions`): approvals are allowed automatically, except a
  Bash/PowerShell command that looks like it deletes a drive root, a home folder or the working
  folder itself, which still asks. The check is a simple pattern, not a parser (follow-up).
- **Questions** (`AskUserQuestion`): 1–4 questions, at most 32 options each, otherwise denied
  without asking. Asked one step at a time with `allowOther:true`; `goto` moves to any
  step, answered or not (an earlier answer or unsent words come back as `prefill`), and the set goes
  back only when every step has an answer that was sent; `cancelled` denies with "no answer was given". Answers
  return as `updatedInput.answers` keyed by question text. Once a set is answered or
  skipped the worker also sends `question_record` `{dismissed, questions}` (each with its options and
  `answer`), which the host keeps as a transcript row; a set withdrawn by a Stop leaves none.
- **Plan approval** (`ExitPlanMode`): `confirm` with `Approve plan` / `Keep planning`; approve
  allows, anything else denies so Claude keeps planning. A plan over 64 KiB offers only
  `Keep planning`.
- Pending interactions are dismissed when a turn settles or is stopped, and when the CLI withdraws
  a request (`control_cancel_request`).

## Environment and executable

- **Credentials stay with the CLI:** `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
  `CLAUDE_CODE_OAUTH_TOKEN` and `CLAUDECODE` are removed from the claude child's environment unless
  `claude.apiKeyMode` is true (compared case-insensitively, as Windows does). The one thing set
  after that stripping is the user's saved long-lived Claude token: the host hands it over in
  `HELM_CLAUDE_TOKEN`, the worker reads it once, removes it from its own environment and sets it as
  `CLAUDE_CODE_OAUTH_TOKEN` on the claude child only, so the child never refreshes a sign-in. It is
  never put in arguments or logs, never passed to MCP servers, and never given to a chat on a local
  model; `HELM_CLAUDE_TOKEN` is stripped from every child. `CLAUDE_CODE_ENTRYPOINT`
  and `CLAUDE_CODE_SSE_PORT` are always removed. `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` and
  `DISABLE_AUTOUPDATER=1` are always set. The one exception is a chat on a local model server
  (next section): it gets that server's address and key instead, never the user's sign-in.
- **Finding claude:** it is resolved as `HELM_CLAUDE_PATH`, then `claude.exe` on PATH, then
  `~/.local/bin/claude.exe`, then the newest `~/.vscode/extensions/anthropic.claude-code-*`
  native binary. Wrapper scripts (`.cmd`, `.bat`, `.ps1`, ...) are refused, including an explicit
  `claude.command` in `launch.json`. The CLI's process tree is ended with `taskkill /T /F` on
  Windows (a process group kill on Linux); the host's Job Object is the backstop.

## Chats on a local model server

A launch with `claude.local` `{baseUrl, model, contextTokens?, maxOutputTokens?, thinkingTokens?}` runs
Claude Code against a model server on this machine. Claude Code is still the harness: the same flags,
tools, hooks and stream-json, with a different place to send its requests.

- **The key** comes in the worker's environment as `HELM_LOCAL_MODEL_KEY` (never in `launch.json`).
  `main.ts` reads it once, removes it from the worker's own environment, and passes it on only as
  the claude child's `ANTHROPIC_AUTH_TOKEN` (never on the command line). Helm's own MCP client never
  gives it to the MCP servers it starts, but the claude child holds it, so Claude Code's hooks, its
  Bash commands and, with tools set to Full, its own native MCP servers inherit it. It is the key to
  a server on this machine and nothing else. A launch with no key gets the token `local`, so Claude
  Code never falls back to the user's sign-in. Nothing logs it.
- **The address** must be plain `http` to `127.0.0.1`, `localhost` or `::1`, with no user or password
  in it. Anything else makes `get_state` fail before claude is started, so the key and the prompts
  cannot be sent to another host.
- **What the child gets**, with the Anthropic credential variables, `ANTHROPIC_CUSTOM_HEADERS` and every
  `CLAUDE_CODE_USE_*` of the user's removed (API-key mode or not): `ANTHROPIC_BASE_URL`,
  `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_MODEL`, `ANTHROPIC_SMALL_FAST_MODEL` and
  `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL` and `CLAUDE_CODE_SUBAGENT_MODEL` (all the local model,
  so the small-model jobs and sub-agents stay local, whatever the user set for Claude), `CLAUDE_CODE_MAX_CONTEXT_TOKENS` and `CLAUDE_CODE_MAX_OUTPUT_TOKENS` when
  known, `MAX_THINKING_TOKENS`, `CLAUDE_CODE_USE_GATEWAY=1`, `ENABLE_TOOL_SEARCH=false`,
  `API_TIMEOUT_MS`, `CLAUDE_STREAM_IDLE_TIMEOUT_MS` and `CLAUDE_CODE_RETRY_WATCHDOG` (below, under queueing), and the
  loopback names added to `NO_PROXY`, so a proxy variable never carries local traffic (or the key) off
  the machine. `--model` is the server's model name, and `--settings` gains `skipWebFetchPreflight` and
  an `env` block (below).
- **The address is pinned in `--settings` too.** Claude Code applies the `env` block of a user settings
  file on top of the process environment. Observed with the real binary: a user `settings.json` setting
  `ANTHROPIC_BASE_URL` to a dead address sent every request there (the fake received none and Claude
  Code retried for minutes), and the same launch with the pin reached the fake. A project settings file's
  `env` did not override in print mode, but the pin covers both. The block holds the base URL, gateway
  mode, every model slot (the `ANTHROPIC_*MODEL` names and `CLAUDE_CODE_SUBAGENT_MODEL`) and the switches for
  the other providers (`CLAUDE_CODE_USE_BEDROCK`, `_VERTEX`, `_FOUNDRY`, `_MANTLE`, `_ANTHROPIC_AWS`,
  `_ANTHROPIC_GOOGLE_CLOUD`) set to `0`, over any `env` in the launch's own customizations. The token is
  never in it.
- **Effort is a thinking budget.** No `--effort` flag, and `get_state` still reports the chat's
  effort. The budget is `low` 0 (thinking off), `medium` 4096, `high` 8192, `xhigh` 16384, `max` 32768
  (`LOCAL_THINKING_TOKENS` in `protocol/types.ts`); the launch's own `thinkingTokens` is used only
  when the launch carries no effort. `set_thinking_level` on a local chat sends `set_max_thinking_tokens`
  instead of `apply_flag_settings`; it applies from the next turn (a running turn keeps its budget).
- **Tools.** `WebSearch` is disallowed (it is a server-side tool of Anthropic's API). `WebFetch` stays: it
  fetches on this machine and its summary goes to the small model, which is the local model.

What Claude Code 2.1.289 actually sent, read off the fake local server with the real binary (a scratch
profile, the fake as base URL, `HTTPS_PROXY` pointed at a sink that records and refuses connections;
nothing left the machine, and no real model or server was involved):

| Launch | `thinking` | other body fields | `anthropic-beta` |
|---|---|---|---|
| base URL + token + model only, `MAX_THINKING_TOKENS=8192` | `{type:"adaptive", display:"updates"}`; the number is never sent | `output_config:{effort:"high"}` (a default: no `--effort` was passed), `context_management`, `safeguards` | ten flags (context management, effort, thinking display, ...) |
| the same with `MAX_THINKING_TOKENS=0` | none | `output_config` still there | fewer |
| **plus `CLAUDE_CODE_USE_GATEWAY=1`** | `{type:"enabled", budget_tokens:N}`: N is the variable, at least 1024, at most `max_tokens - 1`; none at 0 | no `output_config`, no `context_management` | `interleaved-thinking-2025-05-14` and three Claude Code flags |

- So the thinking budget only means something in gateway mode, and gateway mode also leaves out the
  Anthropic-only fields a local server may not know. That is why local launches set it.
- `CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING` and the `ANTHROPIC_DEFAULT_*_MODEL_SUPPORTED_CAPABILITIES`
  variables changed nothing outside gateway mode.
- Gateway mode alone defers `WebFetch`, `NotebookEdit`, `SendMessage` and `TaskStop` behind a
  `ToolSearch` tool, whose results the API server expands (a local server does not).
  `ENABLE_TOOL_SEARCH=false` puts them all back in the list.
- Through the worker: effort `high` sent budget 8192; after `set_thinking_level low` the next request
  carried no `thinking`; after `max` it carried 31999 (the default 32000 `max_tokens`, less one). A tool
  call streamed by the fake (a `tool_use` block, then a plain text answer to the tool result) ran as it
  does on Anthropic's API. Requests are plain `POST /v1/messages` with `Authorization: Bearer <local key>`
  and `anthropic-version: 2023-06-01`; no `x-api-key`, no other path, and no call to Anthropic.
- **A slow first token does not time out.** With the fake holding the response for 130 s (a model being
  loaded), Claude Code waited and completed the turn from a single request.
- **Queueing.** A server that has the graphics card busy leaves a request unanswered, or answers that it
  is busy, for as long as that takes. Observed on 2.1.358 with the real binary against a scripted server,
  for a chat's own requests and a sub-agent's:

  | The server | With Claude Code's own limits | With the launch's |
  |---|---|---|
  | says nothing, before the answer starts | cut at 300 s and asked again, losing its place | one request, answered after 700 s |
  | goes silent in the middle of an answer | cut at 300 s; the turn ends "success" with half a text | the rest arrives after 700 s |
  | answers 529 or 429 | fails after ten tries, about 180 s (tried with 529) | keeps trying (300 tries); the waits grow to about five minutes and `Retry-After` is ignored |
  | answers 503, or refuses the connection | fails after ten tries, about 180 s (tried with refused connections) | keeps trying, at most 40 s apart |

  The launch pins `CLAUDE_STREAM_IDLE_TIMEOUT_MS=1800000` (the most Claude Code allows, so 30 minutes of
  silence should be the longest wait on one request; 700 s is the longest tried), `CLAUDE_CODE_RETRY_WATCHDOG=1`, and
  `API_TIMEOUT_MS=3600000`, without which a request is dropped at 600 s whatever the other two say.
  `API_MAX_RETRIES` changed nothing. A request that is held keeps its place; one answered 529 may come
  back minutes after the card is free, so a server should hold a request, or answer 503.
  The other side of that: 500 and 401 are retried the same way, so a server that is broken or gone no longer
  ends the turn by itself for hours. 400 and 404 still end it at once.
  While it waits for the next try Claude Code repeats the `api_retry` record of the same attempt every 30 s,
  counting down; the translator opens one retry per attempt. (The host separately keeps such a chat out of
  its own "no output for a while" flag while the queue wait lasts.)
- `total_cost_usd` in the result line is a non-zero estimate for a model Claude Code does not know;
  the host ignores it for local chats.
- Not observed (needs a long chat or a real server): what `CLAUDE_CODE_MAX_CONTEXT_TOKENS` does to
  auto-compaction, and WebFetch end to end (it upgrades `http` URLs to `https`, so a plain-http fake
  page cannot serve it). Without `skipWebFetchPreflight`, WebFetch asks `api.anthropic.com` whether each
  site may be fetched (no credentials, but the site's name is in the query); a local chat skips that call.

## Observed CLI behaviour (claude.exe 2.1.289, 2026-10-17)

Observed by driving the real CLI over stream-json (haiku, a neutral temp folder, `CLAUDECODE`
stripped, setting sources `project,local`). Control-request names were cross-checked against the
public Agent SDK type definitions; no SDK code is used or copied.

- **Message lifecycle.** The CLI reports capability `msg_lifecycle_v1` in `system/init` and writes
  `{type:"command_lifecycle", command_uuid, state}` for every user message that carries a uuid.
  States: `queued` (written within milliseconds of receipt), `started` (the CLI took the message
  into a turn), `completed` (that turn ended) and `cancelled`.
  - A message sent while idle goes `queued` then `started` at once; the `--replay-user-messages`
    echo follows about a second later.
  - A message sent **during** a turn goes `queued` and then waits. At the next tool boundary (after
    the running tool calls return) the CLI writes the echo and `started`, and the same turn's next
    model request sees it. A message still waiting when the turn ends opens the next turn.
  - So `started` is the "read" signal, distinct from the acknowledgement (`queued`). The first
    rule, "the echo is the ack", is too late for a mid-turn message: its echo only arrives when it
    is read, which can be minutes behind a long tool call.
- **Foreground tasks.** A foreground Bash call becomes a CLI task about 3–4 s after it starts:
  `system/task_started {task_id, tool_use_id, is_backgrounded:false, task_type:"local_bash"}`.
  Before that there is no task to move or stop. Subagent calls report `task_type:"local_agent"`.
- **`background_tasks {tool_use_id?}`** answers `{backgrounded:true}`. The blocked call returns at
  once with a tool result saying it was moved to the background (with its task id) and the turn
  carries on. With no `tool_use_id` every foreground task moves. The CLI then writes
  `system/background_tasks_changed {tasks:[{task_id, task_type, description}]}` (the full list
  each time) and `system/task_updated {task_id, patch}`; on completion `task_notification`.
- **`stop_task {task_id}`** works on a foreground Bash task too: that call fails (`Exit code 137`,
  `[killed]`, `is_error`) and the turn carries on. So per-tool Stop is available for Bash once the
  call is a task.
- **`cancel_async_message {message_uuid}`** answers `{cancelled:true}` and writes lifecycle
  `cancelled` for a message that is still waiting; `{cancelled:false}` once it has been read.
- **`interrupt {cancel_queued?}`** answers `{still_queued:[uuid...]}`; with `cancel_queued:true`
  it answers `{still_queued:[], cancelled:[uuid...]}` and writes lifecycle `cancelled` for each.
  An interrupt that lands during a foreground Bash call did **not** end the turn until that shell
  finished (30 s in that run).
- **`priority:"now"`** on a user message sent during a Bash call did not interrupt anything in
  2.1.289; it was only queued.
- **Hooks.** `initialize` takes `hooks: {PreToolUse: [{matcher:"Bash", hookCallbackIds:[id]}]}`.
  Each matching call sends `control_request {subtype:"hook_callback", callback_id, tool_use_id,
  input:{hook_event_name:"PreToolUse", tool_name, tool_input, tool_use_id, permission_mode, ...}}`.
  Answering `{hookSpecificOutput:{hookEventName:"PreToolUse", permissionDecision:"deny",
  permissionDecisionReason}}` fails the call; the model sees an error tool result starting
  `PreToolUse:Bash hook error:` followed by the reason. `additionalContext` adds a note to the call.
  Hooks fire in bypass-permissions mode too. The CLI echoes each `control_response` we send back
  on stdout; the worker ignores responses it did not ask for.
- **Native tools to disallow** (from the `init` tool list): `CronCreate`, `CronDelete`,
  `CronList`, `ScheduleWakeup`, `RemoteTrigger` (schedules), `EnterWorktree`, `ExitWorktree`
  (worktrees).
- **Plugin folder (`--plugin-dir`, observed 2026-11-03).** The flag loads one plugin folder per
  occurrence. The folder needs `.claude-plugin/plugin.json` (with a `name`) and its skills as
  `skills/<name>/SKILL.md` with a `description:` in the front matter. A plugin skill is reported
  in the `initialize` answer's `commands` as `<pluginName>:<skillFolder>`, and its description is
  prefixed `(<pluginName>) ` (probed with a scratch plugin named `probe`: skill folder
  `hello-probe` reported as `probe:hello-probe`, description `(probe) …`). So Helm's own skills
  plugin, named `helm`, shows its skills as `helm:<name>`; the host matches those names back to
  its skills folder and marks them `scope: "helm-skill"` for the `/` menu.
- **Knowledge layers.** Helm keeps rules, skills and agents in layers under `<profile>/knowledge/`:
  `everyone` and one folder per profile. A chat's launch builds up to three plugin folders from
  them, named `helm` (the Everyone layer), `personal` (the chat's profile) and `project` (linked
  folders scoped to the chat's project), so the CLI reports `helm:<name>`, `personal:<name>` and
  `project:<name>`; a plugin with no skills is not passed. The folders are plain copies under
  `<profile>/launch-plugins/<hash>/<plugin>/`, named by a hash of the skills' contents and reused
  while it holds. The same folder carries `agents.json`, the Everyone and the profile agents
  merged (the profile wins a name clash), passed with `--agents`; agents keep their plain names.
  Rules are not a CLI feature here: they reach the chat in a `rules` section of the appended
  prompt, carried by `--append-system-prompt-file` (the text itself only on older CLIs). A chat whose profile is not the PC's home profile is launched with
  `--setting-sources project,local`, so the owner's `~/.claude` rules, skills and settings are not
  read for it; its project's own `CLAUDE.md` and `.claude/skills` load as usual.

### Model and effort changes during a turn (claude.exe 2.1.289, 2026-12-23)

Checked by the live smoke test (`worker/test/live`), through the worker, with the change sent while
the turn's `sleep` command was still running:

- **On the plan:** a haiku turn moved to `sonnet` mid-call. The control request was acknowledged
  while the command still ran, and the reply after the command came from `claude-sonnet-5-5`, in
  the same turn (the reply before it from `claude-haiku-4-5-20251001`). The turn's `usage` event
  carried `contextWindow` 1,000,000, Sonnet's.
- **Against the fake local server** (a scratch config folder, every other connection refused; an
  API key for the Claude case so the fake could stand in): after `set_model` and
  `apply_flag_settings {effortLevel:"low"}` mid-call, the request carrying the command's result
  named the new model and had `output_config:{effort:"low"}`. On a local chat
  `set_max_thinking_tokens` mid-call was acknowledged, but the rest of that turn kept the budget it
  started with (8192); the next turn carried the new one (31999 for `max`).
- `modelUsage` on the result line carries, per model, `contextWindow`, `maxOutputTokens` and
  `canonicalModel` besides the counts. Windows read from it for a few ids: current Sonnet, Opus and
  Fable 1,000,000; generation 4 Sonnet and Opus 200,000 (1,000,000 with `[1m]`); Haiku 200,000; a
  model the CLI does not know 200,000.

### A model Claude no longer runs, and a message sent twice (claude.exe 2.1.358, 2026-12-24)

Probed once, with a made-up Opus id:

- **Launched on it:** `initialize` succeeds. The first message is queued, started and echoed as
  usual, then comes an assistant message with model `<synthetic>`, `error:"model_not_found"` and the
  text "There's an issue with the selected model (<id>). It may not exist or you may not have access
  to it. ...", and a `result` with `is_error:true`, `subtype:"success"` and the same text. The
  process stays usable: after `set_model` to a good model the next message is answered.
- **`set_model` to it:** a control error, "Model '<id>' not found". The model in use stays.
- **The same message uuid again** is never run a second time. In the same process it is only echoed;
  after `--resume` in a new one it is echoed and reported `completed`, with no turn and no `result`.

### Long commands (claude.exe 2.1.358, 2026-12-25)

Observed with the real binary against a scripted server on loopback (a scratch config folder, no
sign-in). `worker/test/live/claude-live.test.ts` repeats the main path.

- **Two time limits do the moving.** `BASH_DEFAULT_TIMEOUT_MS` and `BASH_MAX_TIMEOUT_MS`, both `10000`:
  any foreground `Bash` or `PowerShell` call still running after ten seconds is moved to the
  background, a sub-agent's too, a bare `sleep` too. A call that asks for less is moved at that time.
  A call that asks for more is still moved at ten seconds, and the time it asked for becomes its time
  in the background; otherwise that is 30 minutes (two hours at most), after which it is stopped and
  the agent is told. They are pinned in the `--settings` `env` block, which wins over a user's settings file.
- **What the agent reads** is Claude Code's own: "Command did not complete within its 10s timeout and
  was moved to the background… You will be notified when it completes… do not start a second copy
  while it runs." A chat that has ended its turn is woken by a new turn with the outcome (exit code
  included); one still working gets it at its next step.
- **A background sub-agent** may end its turn on a running command: the command goes on, the sub-agent is
  woken with the outcome, and its parent hears twice (waiting, then finished).
- **A sub-agent its parent waits for** (`run_in_background: false`, and by default every sub-agent
  started by another) loses the command: it is ended with the sub-agent's final answer, as the text it
  reads says. Moving the sub-agent itself to the background later does not save the command.
  Its `PostToolUse` record tells: `tool_response {backgroundTaskId, backgroundEndsWithFinalResponse: true}`.
- **So its end is held** (`worker/src/drivers/claude/longcmd.ts`). A `PostToolUse` note says it may end its
  turn to wait; the `SubagentStop` hook is not answered until `task_notification` arrives, and then with
  `{decision: "block", reason}`: the sub-agent takes another step with the outcome and its report reaches
  the parent. Answering `{}` at that point still loses the result. A command it started in the background
  on purpose is left to Claude Code. A Stop, or stopping the sub-agent, ends the hold at once.
- **A command that ends while the sub-agent writes its last words** is lost the same way: the sub-agent is
  told of it only at its next step, and there is none. So its end is answered with the outcome too, unless
  a step of it (a tool result with its `parent_tool_use_id`) has come since the command ended.
- **A sub-agent that takes no step for ten minutes is stopped**, held or not, and its command with it (seen
  at 600 s with a 12-minute command). `CLAUDE_ASYNC_AGENT_STALL_TIMEOUT_MS=10800000` (three hours, pinned
  with the two limits) lifts that: a 13-minute command's outcome reached the parent, for a sub-agent and
  for one started by another. The cost: a sub-agent stuck in some other way is no longer stopped after ten
  minutes either; a model connection that goes silent still is, by the stream limits. Letting go of the
  hold every eight minutes with "still running" worked too, but costs a model step each time and Claude
  Code overrides a stop hook after eight blocks in a row, which would lose a command of over an hour.
- **The files a moved command changes** after it was moved are not in `shell_changes`, as for any
  background command.

## Delivery, steering and tool control

**Acknowledgement and delivery.**
- A prompt is acknowledged (`{success:true, data:{submissionId, state:"accepted"}}`) on lifecycle
  `queued` for its uuid, or on the echo, whichever comes first. Still 30 s, still never resent.
- Event `submission_delivered {submissionId}` when lifecycle `started` arrives (or the echo, for a
  CLI without lifecycle records). For a prompt that opens a turn it follows the acknowledgement at
  once; for a steer it marks the tool boundary at which Claude read it.
- The user row (`message_start`/`message_end`, role `user`) is now emitted at delivery rather
  than at the acknowledgement, so a steer lands in the transcript where Claude read it. For a
  turn-opening prompt the two moments are milliseconds apart.
- `prompt {streamingBehavior:"steer"}` is written as is. `priority:"now"` is written and, when a
  turn is running, followed by a plain `interrupt` so the message survives and opens the next turn
  (the CLI's own `priority` alone did not interrupt, see the observations above). That turn settles with
  `agent_settled {outcome:"stopped", superseded:true}`, so the host can label it "Superseded by
  your message" rather than as a user Stop.
- A chat that archives itself has its turn ended by the worker with the same `interrupt`, once every other
  call of that step has returned. That turn settles `complete`: the chat finished, nobody stopped it.

**Commands.**

| Command | Shape and answer |
|---|---|
| `get_state` | `data` adds `capabilities {withdraw, deliverNow, stopTool, compact}` (all `true` for Claude Code 2.1.289) and `cliVersion` (the CLI's `get_binary_version` answer; `null` if it does not answer within 3 s). |
| `abort` | Before the interrupt, any foreground tasks are moved to the background (otherwise the interrupt waits for the shell). The interrupt is sent with `cancel_queued:true`; `data` adds `cancelledSubmissionIds`: our submissions the CLI dropped, which the host sends to it again at once, as the next turn. |
| `read_usage` | `{id}` → `data`: the plan's windows and reset times, as the usage helper answers them. Asks the running CLI (`get_usage`), so no model is called. Refused on a chat that runs on a local model server. |
| `withdraw` | `{id, submissionId}` → `data {withdrawn}`; `false` when Claude has already read it (or it is unknown). Uses `cancel_async_message`. |
| `deliver_now` | `{id, submissionId, reason:"wait_limit"\|"send_now", minRunMs}` → `data {result, moved?, blockers?}`. `stopped`: no turn is running. `nothing_waiting`: that submission is no longer unread. `waiting`: an approval, question or plan is open, or no call that can be moved has run for `minRunMs` yet; `blockers [{toolCallId?, name?, kind, runningMs}]` says what holds the message: `kind` is `helm` (a call to Helm's own server), `mcp` (another MCP server's tool), `shell`, `agent`, `native` (a built-in tool that never becomes a task: Read, Grep, WebFetch and the rest), `model` (no tool is running: the model is still writing or thinking; `runningMs` counts from the last tool's end or the turn's start) or `user` (an open card). `unblocked` with `moved:[toolCallId...]`: those calls were moved to the background: foreground Bash and subagent tasks through the CLI's `background_tasks`, calls to Helm's own server by answering them early (see "Calls moved to the background"). It never ends the turn. With `reason:"send_now"` and nothing to move, a plain interrupt is sent instead and the answer is `delivering`. The host writes the first `waiting` answer per message, one every 30 s after, and the moment Claude reads it to `diagnostics/send-timeline.log`. |
| `stop_tool` | `{id, toolCallId, sentAtMs}` → `data {stopped}`. A missing or more than 5 s old `sentAtMs` is refused (`success:false`). A call that is not a stoppable foreground Bash task or a running subagent's Agent call answers `stopped:false`. Uses `stop_task`. |
| `compact` | `{id}`; refused while a turn runs. Sends an internal `/compact` user message and answers `data {state:"compacting"}`; emits `compaction_start {}` then `compaction_end {trigger, ok}` (`ok:false` when the turn ends without a compaction boundary). The compaction runs as a CLI turn, so the host also sees `agent_start` / `agent_settled` for it. |

**Events.**

| Event | Fields |
|---|---|
| `submission_delivered` | `submissionId` |
| `submission_cancelled` | `submissionId`: Claude dropped a message it had not read, on its own (not through a Stop or a withdrawal, whose answers carry it) |
| `background_tasks` | `tasks: [{id, title, command?, kind:"shell"\|"agent", startedAt}]`, the full list each time |
| `shell_changes` | `toolCallId, paths` (absolute, forward slashes; at most 200): the files a Bash call changed, from a git comparison before and after it; sent after the call's `tool_execution_end`, only when there are some |
| `tool_execution_start` | adds `stoppable: false` |
| `tool_execution_update` | `toolCallId, stoppable: true` once the call is a foreground task that `stop_task` can end |
| `compaction_start` | — (also sent when the CLI compacts on its own: the translator reads a `system` record `{subtype:"status", status:"compacting"}` as the start. That trigger has not yet been seen from a live CLI, so an automatic compaction may show no start; a real automatic compaction still ends with its `compact_boundary`, which sends `compaction_end` either way) |

`deliver_now`, `withdraw`, `stop_tool` and `compact` are refused, like `prompt`, until `get_state`
has been answered.

**Kill by name.** A PreToolUse hook on `Bash` and `PowerShell` refuses a command that ends every Node or
Claude Code process by its name, in any chat and any sub-agent (`worker/src/drivers/claude/killbyname.ts`).
A command that cannot be parsed is let through.

**Native tools.** `--disallowedTools` names the seven tools in the observations above.

**Fake claude.** `fakes/claude/fake-claude.ts` reproduces the lifecycle above (queued at once;
read at once when idle, otherwise at a `{"read": true}` step or the turn's end) and answers
`cancel_async_message` and `interrupt {cancel_queued}` from its list of unread messages. Its header
documents the fixture steps (hooks, replies to control requests, conditions, loops,
shorthand records).

## Forks, context and fast mode

- **Fork launch field.** `claude.forkSession: true` together with `claude.resumeSessionId` adds
  `--fork-session`: the CLI resumes the source chat's session as a new session, so a whole-chat
  fork carries Claude's history without the worker touching any transcript file. The host sets it
  only on a fork's first launch; afterwards the fork's own session id is resumed as usual. A
  message fork cannot be cut that way, so it starts a fresh session and its first prompt carries
  the history up to the chosen reply as a `context` block.
- **`prompt.context`** (string, optional): sent to Claude as a second text content block after
  the message text. The host uses it for the panel-context block and a fork's carried history.
- **`claude.fastMode`** (boolean): always sent as `--settings {"fastMode": …}`; a `fastMode` key
  inside `claude.settings` is dropped, and anything but `true` is off.

## Native subagents

Observed on claude.exe 2.1.289 (haiku, a neutral temp folder, two subagents in parallel), and
implemented in `worker/src/drivers/claude/translate.ts`.

- **Agent calls run in the background by default.** The parent's `Agent` tool call (older CLIs:
  `Task`) gets `system/task_started {task_id, tool_use_id, task_type:"local_agent",
  is_backgrounded:true, description, subagent_type, prompt}` and its tool result at once ("Async
  agent launched successfully…"). The parent's turn can settle while its agents keep working; when
  one finishes the CLI starts a new turn on its own to tell the parent.
- **Inside a subagent** the CLI writes whole `assistant` and `user` records carrying
  `parent_tool_use_id` (the Agent call's id) plus `subagent_type` and `task_description`. No partial
  stream events were seen for subagents. A subagent that spawns its own agent uses that inner call's
  id, which the parent transcript never saw.
- **Progress:** `system/task_progress {task_id, tool_use_id, description, last_tool_name,
  usage:{total_tokens, tool_uses, duration_ms}}` after each subagent tool call.
- **End:** `system/task_updated {task_id, patch:{status}}`, then `system/task_notification {task_id,
  tool_use_id, status: completed | failed | stopped, summary, usage?}`. For a completed agent the
  summary was its final message; for a stopped one it was the description.
- **`stop_task {task_id}` stops one subagent:** answered with success, then `task_updated
  {status:"killed"}`, `task_notification {status:"stopped"}` and an "[Request interrupted by
  user]" user record inside the subagent. The other agents and the parent carry on. The worker's
  `stop_tool` with the Agent call's id routes to it: the driver looks the task up
  with the translator's `subagentTaskId(toolCallId)` and sends `stop_task`; `get_state`'s
  capabilities carry `stopSubagent: true`, which shows the per-agent Stop.

**Events** (keyed by the parent's Agent tool call id; the Agent call is still an ordinary tool row):

| Event | Fields |
|---|---|
| `subagent_start` | `toolCallId, agentType, name, description, assignment, startedAt` |
| `subagent_step` | `toolCallId, text, tool?, model?, tokens?, toolUses?` |
| `subagent_end` | `toolCallId, status: completed \| failed \| stopped, durationMs, report?, error?, model?, tokens?, toolUses?` |

Choices made here:
- `agentType` is the call's `subagent_type` (`general-purpose` when absent); `name` is the call's
  `name` argument when it has one, else its `description`. `assignment` is the prompt's first three
  non-empty lines, at most 400 characters.
- A step is the subagent's newest tool call (`tool` plus its command, path, pattern, URL or
  description, first line, at most 200 characters) or the first line of its newest narration.
  `task_progress` supplies the token and tool-use counts. Steps are paced to at most two a second
  per subagent; within a window the newest state wins and goes out at the window's end. A pending
  step is dropped when the agent ends.
- `model` is the `message.model` of the subagent's first assistant record: what the API says ran,
  not what the Agent call asked for (its `model` argument is ignored). A synthetic reply
  (`<synthetic>`) names none. It is sent on every later step and on the end; a first reply that only
  thinks has no step, so the model goes out as a step with the text so far. An agent that never
  replied sends none. In a chat on a local model the name is the server's own; the host shows the
  chat's own model id there instead, since every request of the chat goes to that one server.
- The report is the subagent's last text message (a message split over several records is joined),
  else the task notification's summary; for a foreground agent, the Agent call's result. At most
  64 KiB.
- A foreground agent (no background flag and a result that is not the launch receipt) ends with its
  call: an error result fails it. When the turn settles, foreground agents still open end `stopped`
  (after a Stop) or `failed`; background agents run on. When the worker loses the CLI every open
  agent ends `failed`.
- Records for an unknown parent (nested agents, or agents of an earlier worker) are ignored.

## The composer's permission-mode pick

| Line | Direction | Fields and behaviour |
|---|---|---|
| `set_permission_mode` | host → worker, no id, no response | `mode`: `bypassPermissions`, `default`, `acceptEdits` or `plan` (anything else is logged and dropped). Sent to a live worker when the user picks, and as a start line to the chat's next worker. The driver sends Claude Code's `set_permission_mode` control request at once when no turn is open, else before the next prompt (with model and effort). |
| `permission_mode` | worker → host | Unchanged meaning; now also sent by the driver when a pick is accepted, and read first-hand from the CLI's `system` init/status records (the translator's duplicate is dropped). |
| `permission_mode_kept` | worker → host | `mode` or `null`. After a pick: the mode the chat is really in, so the next worker starts there. Sent when a pick is accepted, when Claude Code moves to another mode by itself (leaving plan mode), and on a refused pick (the last mode that took, or `null` to drop the pick). |

Skip permission prompts (the launch flag) auto-allows tool requests only until a pick that asks;
after `default`, `acceptEdits` or `plan` the CLI's requests become approval cards.

## Sub-agent limits and the tool output cap

Launch fields (`claude`): `subagentSoftTurns` (0 or absent: no limits), `subagentHardStop` (true:
refuse past the hard limit; otherwise only remind) and `toolOutputCap` (true: cut long tool
results). They come from Settings → Runtime through `claude-runtime.json`, read when a worker
starts. The limits are off unless the setting is "all chats" (the host sets `subagentSoftTurns` to 0),
and then with notes only by default.

**Sub-agent limits** (`worker/src/drivers/claude/limits.ts`). With a non-zero `subagentSoftTurns`
the worker registers one more `PreToolUse` hook, matcher `.*`, callback `helm-subagent-budget`.
Calls with no `agent_id` and whose tool-use id was not seen in a sub-agent's assistant record (the
chat's own agent) are always allowed and never counted. For a sub-agent:
- Turns are its tool calls, counted from the hook. Context is read from the usage of its latest
  assistant record (`parent_tool_use_id` set): `input_tokens + cache_read_input_tokens +
  cache_creation_input_tokens`.
- First call: `additionalContext` asks for a short final report (a few lines, detail in a file).
- At the soft limit (default 100 calls, or 300k tokens of context): `additionalContext` telling it
  to finish its step, write a short hand-off and stop; repeated every five calls.
- Past 130% of either limit: with `subagentHardStop`, `permissionDecision: "deny"` with the same
  instruction (the sub-agent's reply is the way out); without it, the reminder continues.
- Only when limits apply, the chat's own agent's instructions get one paragraph saying so (and to ask sub-agents for short
  reports).
Not verified against a live CLI: that a sub-agent sees a PreToolUse `additionalContext` note (it is
documented for hooks in general; the fake CLI does not model sub-agent hooks).

**Tool output cap** (`worker/src/hosttools/cap.ts`). A result of the helm server's tools (host
tools and the MCP tools it proxies, including through `app_mcp_call`) longer than 5,000 characters
keeps its first ~3,250 and last ~1,750 characters around a marker saying how much was cut and
where the whole text is (a file under the system temp folder, `helm-tool-output`, cleared after a
day; if it cannot be written the marker says to ask for less). The structured copy of the result is
dropped when it is cut. Tool discovery (`app_list_tools`, `app_mcp_tools`) is exempt.

**Calls moved to the background** (`worker/src/hosttools/server.ts`, `background.ts`). Claude Code
reads a message sent during a turn only once every running tool call has returned, so one slow call
to Helm's server holds the message until it ends. A root agent's call through the helm server (a
host tool, or an MCP tool Helm proxies) that is still running after 30 s, or that `deliver_now`
asks to move once it has run `minRunMs`, is answered early with
`{state:"background", callId, tool, message}`; `callId` is the call's tool-use id. The message tells
the agent the call is still running, not to call it again, how to fetch it, and (for a tool that
may change things, which includes every proxied MCP tool) that it may still change things. The
request keeps running with its own cancel, so a cancel from the CLI after the move does not reach
it; when it ends the worker writes a `notice` line for the transcript. Never moved: a sub-agent's
call, an unattributed call, `app_list_tools`, `app_mcp_tools` and `app_background_result`.

The worker answers `app_background_result` itself (when the host lists it): with a `callId`, a
finished call's result (`{state:"done", callId, tool, result}`, or the call's own error), or for a
running one `{state:"running", ...}` after waiting up to 20 s; an unknown id is refused; with no
`callId`, the list of held calls. It keeps at most 32 calls; a result goes 10 minutes after it is
read or 30 minutes after its call finished. Running calls are never dropped, so when all 32 slots
are running calls the next slow call simply stays in the foreground. Nothing is pushed to the
agent when a call finishes: it asks.

Claude Code's built-in tools (Read, Bash, Grep and the rest) produce their output inside the CLI,
so Helm does not cap it; the CLI's own limits apply. A `PostToolUse` hook can replace it
(`updatedToolOutput`, in the tool's own shape), which Helm uses to take secrets out of it
(`worker/src/drivers/claude/outputredact.ts`). A failed call goes to `PostToolUseFailure`, which
cannot replace anything: what a failed command printed reaches the model as it is.

## Rule notes

Registered when the launch carries `claude.ruleMatcher` (the shells and the tools that change a
file, always, so a command or edit rule added later reaches a running chat; the tools a rule with a
moment trigger names; and the tools that save a rule, a memory or a guide line. The matcher arrives
fixed at the chat's start and does not change mid-worker, so a new rule about another tool, or about
a folder or machine on a read, waits for the chat's next start): one
`PreToolUse` entry, that matcher, callback `helm-rule-notes`. It rides on its own: a chat needs no
host tools for it.

| Line | Direction | Fields and behaviour |
|---|---|---|
| `rule_check` | worker → host | `id`, `tool` (the tool's full name), `input` (over 64 KiB it goes as its path fields only — `file_path`, `notebook_path`, `path`, `paths` — so a big Write or Edit still matches its folder; nothing left is `{}`), `cwd?` (the hook input's), `root?` (the chat's own folder, when there is no cwd), `epoch` (`<worker session id>:<compactions>`: it changes with a new worker or a compaction, which restarts the notes), `agentId?` (the sub-agent making the call; its notes and refusals count apart from the root chat's), `words?` (Bash, PowerShell and Monitor only, for a command of at most 64 KiB: every command the line runs, each as its words, with wrappers skipped and nested shells and substitutions opened; `[]` for a line that cannot be followed). |
| `rule_verdict` | host → worker, no response | `id`, then at most one of: `waitMs` (the answer takes longer: wait this long for the next `rule_verdict` of the same id, at most 45 s), `stop` (a refusal carrying the rule as the reason: a one-time hold, or a block), or `context` (the note for the call) with `shown` (`[{key, revision}]`: which rules that note carried), and with either a `row` (the transcript's line: the rule's title, who it went to and why). |
| `rules_shown` | worker → host event | The worker shows the note through the hook answer and confirms it: `text` (the verdict's `row`), `keys` (the `shown` pairs echoed back — only now are they spent for this context), `agentId`. |
| `rule_stopped` | worker → host event | A rule refused the call: `text` (the verdict's `row`), which stays visible in the transcript. |

No answer within `limits.ruleNoteTimeoutMs` (1.5 s): the call is let through and a warning is
logged; a rule is a guard, not a wall, and a slow host never holds work up. A `stop` from a rule
that holds once refuses that one call, and the same call sent again goes through (the refusal is
spent for the context); a blocking rule answers `stop` every time.

## Rules for sub-agents

A sub-agent gets none of the chat's appended prompt, so none of its rules. When rules are marked
`helpers: true` the launch carries them as one text, `claude.helperRules`, and `initialize` takes
`hooks.SubagentStart = [{hookCallbackIds:["helm-helper-rules"]}]`. As each sub-agent starts, the CLI
sends `hook_callback` with `input.hook_event_name: "SubagentStart"`, `agent_id` and `agent_type`; the
worker answers `{hookSpecificOutput:{hookEventName:"SubagentStart", additionalContext}}`.

Observed on claude 2.1.358 against a local fake server: the text is in the sub-agent's first request
(as `SubagentStart hook additional context: ...`), for a foreground and a background sub-agent, and
never in the chat's own requests. Past 10,000 characters the CLI saves the text to a file and shows
only its first 2 KB, so the host keeps it under 9,000.

## Turn-end (Stop) hook

Registered only when the launch carries `HELM_STARTUP_GATE=1`, which the host sets while a chat was
told its project's startup instructions and has not reported them done: `initialize` takes
`hooks.Stop = [{hookCallbackIds:["helm-startup-stop"]}]` beside the `PreToolUse` entries. When the
main agent is about to stop, the CLI sends `hook_callback` with `input.stop_hook_active` (true when
this stop already follows a block).

- `stop_hook_active: true`: answered `{}` at once, so a stop is blocked at most once in a row.
- Otherwise the worker asks the host (`app_startup_turn_end`, no arguments, 5 s, soft). On
  `{block: true, reason}` the worker answers `{decision:"block", reason}`; the agent reads the
  reason and carries on.
- Any other answer, a failure or no answer in time: `{}`.

## End-of-turn job check

Registered on every launch with host tools: `initialize` takes
`hooks.Stop = [{hookCallbackIds:["helm-end-check"]}]` beside the startup gate's. When the main
agent is about to stop, the worker asks the host (`app_end_check_command`, no arguments, 5 s) for
the command the chat's job declares (`app_create_chat` / `app_update_chat`, `endCheck`), so a
command set, changed or cleared counts at the next turn end without a new worker. No command:
`{}`. No answer: `{}` and a `notice` that no check ran. Otherwise the worker runs the command in
the chat's folder (through a shell, at most 55 s counting the question, keeping the last 8 KiB of
its output):

- exit 0: answered `{}`; the turn ends.
- failure, on a stop that is not already a block continuation: answered
  `{decision:"block", reason}` with the check's output tail and a correction naming the one way
  a local model fails to run a step (the call written as message text instead of a tool call).
  The agent reads the reason and carries on.
- failure on a stop that follows a block (`stop_hook_active`): answered `{}`, and a `notice`
  says the check failed twice and the job is not proven. The cap is one block per chain, as in
  the startup hook: a job that cannot pass its check is flagged, not looped on.
- in a chat on a local model, the first such second failure of a command (per worker) blocks
  once more instead: the reason tells the chat to put one short question to a Claude chat
  (`app_create_chat`, model `sonnet`, effort `medium`, the command, its output and what was
  tried, answered with `app_send_message`), end its turn and apply the answer when it arrives.
  Every later failure of that command goes to the notice.

The command runs with the worker's own privileges in the chat's folder, declared by whoever
made or updated the chat; only its output ever reaches the reason or the notice, never the
environment. A check that outlives the CLI's hook window is read as a pass, so checks are
meant to be fast.
