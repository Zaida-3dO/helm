# CLAUDE.md — Helm

Helm is a desktop workspace for running and supervising AI coding agents: a Tauri 2 app with a Rust host, a React renderer
and one Node worker per active chat that drives Claude Code. Windows first; Linux second; macOS is not supported. `README.md`
says what the app does; this file is what an agent working on the code needs.

## Where things are

| Path | What | Read before changing it |
|---|---|---|
| `host/` | Rust crates in `host/crates/`, the Tauri app in `host/app/` | `host/README.md` (adding ops, tables, services, preferences) |
| `ui/` | React + TypeScript renderer (Vite) | `ui/TESTIDS.md` (stable e2e hooks) |
| `worker/` | Node chat worker, the Claude Code driver, guard hooks | `worker/PROTOCOL-NOTES.md` |
| `helpers/` | Short-lived Node jobs the host starts (titles, autocomplete, usage) | |
| `fakes/`, `checks/` | Test doubles; end-to-end checks, live checks, benchmarks | |
| `hub/` | The optional home-server service, its own Cargo workspace | `hub/README.md` |
| `tools/` | Add-ons built without the rest, such as the VS Code extension | |
| `docs/roadmap.md` | Where the app is going next | |

Also: `host/crates/chats/SESSION-FORMAT.md` (the per-chat session log), `host/crates/usage/NOTES.md` (what the usage meter reads).

## Build and test

`docs/build-and-test.md` has a row for every part: read the row for the part you change. The everyday ones:

- Rust: `cargo build --workspace`; `cargo test -p <crate>`, plus `cargo fmt --all --check` and
  `cargo clippy --workspace --all-targets -- -D warnings`. If `cargo` is missing: `export PATH="$HOME/.cargo/bin:$PATH"`.
- UI: `npm run build -w ui`, `npm test -w ui`. Worker: `npm test` in `worker/`.
- Needs Node 22.19+ and npm (never pnpm), the Visual Studio 2022 C++ build tools and WebView2.
- Set `HELM_PROFILE_DIR` to a scratch folder for every test build, so an installed Helm is never touched.

**Fewer tests that cover more.** Every test file slows every run.
- Add a row to an existing table-driven test before writing a new test; never a new test file for a small fix.
- One end-to-end check that walks a whole flow beats one per step.
- Test behaviour that a user or another component relies on, not private helpers or wording.

**CI runs only** by hand (`workflow_dispatch`) or on pull requests labelled `checkpoint`: minutes are limited and Windows
minutes count double. Never add a `push` or plain `pull_request` trigger. Everything else is verified locally, and a local
`npm run e2e -w checks` is the e2e gate, because WebView2's DevTools port never opens on GitHub's runner.

## Hard rules

1. **Claude sign-in.** Claude is used only through the unmodified `claude` binary under the user's own account. Never read
   `~/.claude/.credentials.json` or any other token store of Claude Code's, and never call `api.anthropic.com/api/oauth/*`.
   The worker strips `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_OAUTH_TOKEN` and
   `CLAUDECODE` from the claude child's environment, except in API-key mode and these three cases:
   - **A saved sign-in token** (`claude setup-token`) is sealed in Helm's credential store and handed over in
     `HELM_CLAUDE_TOKEN`, only to a process that launches claude. That process removes it from its own environment and sets
     `CLAUDE_CODE_OAUTH_TOKEN` on the claude child alone. It never reaches Helm's MCP client or the servers it starts, a chat
     on a local model, an API-key launch, the usage meter, a command line or a log.
   - **A local model server** on this machine: the chat gets its loopback address (plain http to `127.0.0.1`, `localhost` or
     `::1`; anything else is refused) and that server's own key, through `HELM_LOCAL_MODEL_KEY`. It never gets the user's
     sign-in, the saved token or an Anthropic key, and the key is never logged.
   - **A pay-as-you-go model** (OpenRouter): the chat gets the loopback address of Helm's own relay and a token only that
     relay knows, through the same `HELM_LOCAL_MODEL_KEY`. The service's key stays in the host, which adds it to each request
     after checking the user's monthly limit. No Claude model is offered this way: Claude is used only as the first line says.

   Whatever the claude child starts (hooks, Bash commands, its own MCP servers) inherits what the child holds. Read the
   hand-over in `docs/sign-in.md` before you change any of this.
2. **Windows.** Never `rm -rf` or `git worktree remove` a folder that holds a `node_modules` junction: `rmdir` the junction
   first. Never create a file named `nul`, `con`, `aux` or `prn` (in Git Bash write `/dev/null`). Start real `.exe` files,
   never `.cmd` or `.bat` shims. Git worktrees go in
   the project's own folder, beside the checkout (`..\<name>`), with a short name (Settings may name another root): long
   paths fail.
3. **No secrets in output.** Never print environment variables, tokens or credential files, and no test or log line echoes a
   token. If a hook blocks such a command, do not work around it.
4. **Stage by path:** `git add <paths>`, never `-A` or `.`; check `git status` before you commit.

## Access: permissions are never a blocker

Every setting and every tool can be used by chats directly, with a notice for the user and an Undo. Approval is only for what
the owner asked to restrict, or what is truly dangerous: it hands over a secret, sends a recording of the user's voice
somewhere, starts a program, bypasses permissions, or changes what chats may decide alone. Almost nothing qualifies.

- **Two ways, and no third:** `Access::Direct` (applied, with notice and Undo) or `Access::Approval(reason)` (the chat stages
  it with `app_stage_settings`, the user approves one card). The type is in `helm_core::prefs::classes`; one place decides
  (`settings_allow::route`) and one words the answer (`stage_message`). A part of a Direct key that needs approval goes in the
  extension's `staged_parts`. The reason names the danger in one line. A test caps how many there may be; the commit that
  raises the cap explains why.
- **Never a flat refusal.** No text a chat reads tells it to ask the user to do the thing. The answer names the exact next
  call. A secret never passes through a chat: the chat stages `credentials` for a Settings page and the user types it there.
  A test scans for such text.
- **Nobody on an install has a right another lacks.** Things are `Shared` or `Personal` (`helm_core::scope::Scope`). Personal
  is only a default view: anyone can still list, read, change or delete another person's item by naming them (`person`), with
  the same notice and Undo.
