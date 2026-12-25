# Plan-usage meter: what is known and what is not

Recorded, not guessed. Observed on a Windows dev machine with Claude Code 2.1.289 (2026-10-18)
unless noted.

## The control request

- `helpers/usage` starts `claude` in stream-json print mode with an empty strict MCP config and no
  setting sources, then sends three control requests and **no user message**: `initialize`,
  `get_binary_version` and `get_usage` (`skip_behaviors: true`). No model call is made.
- The `get_usage` answer carries `subscription_type`, `rate_limits_available` and `rate_limits`.
  Inside `rate_limits`, the fields Helm reads are `five_hour` and `seven_day` (each
  `utilization`, a percent, and `resets_at`, an ISO time) and `model_scoped` (a list of
  `display_name`, `utilization`, `resets_at`). `seven_day_opus` and `seven_day_sonnet` are read when
  present. The answer also carries `limits`, `extra_usage` and `seven_day_breakdown`; Helm ignores
  them.
- The windows seen with a Max plan: the 5-hour window, the weekly window, and one per-model weekly
  window (named by the binary's display name).
- The request is marked experimental upstream. A binary that answers with an error, exits or says
  nothing is the "unsupported" readiness state, not a failure. A sign-in with no plan limits
  (an API key or another provider) is the "no limits" state.
- `get_binary_version` is asked first so the readiness text can name the version. It is optional:
  an answer of any other kind leaves the version unknown.

## `rate_limit_event`

- Observed with Claude Code 2.1.358, on an ordinary answer: `rate_limit_info` holds `status`,
  `rateLimitType` (the window that limits most), `utilization`, `resetsAt`, `overageStatus`,
  `isUsingOverage` and `unifiedWindows`, with the figures of `five_hour` and `seven_day`. So a chat
  that is working keeps the meter current, and the host's own read drops to once an hour.
- `utilization` is a fraction and can pass 1; reset times are epoch **seconds**.
- `status` says whether Claude took the request: `allowed` and `allowed_warning` do, `rejected` does
  not, unless `overageStatus` is allowed (paid extra usage carries on). `isUsingOverage` is no proof:
  it stays true after extra usage has run out. The `status` inside a window is about that window's
  figure, not about the request.
- **Not observed:** an event for a refused request. The error text of the turn that ended at a limit
  is the second source, and a status word Helm does not know says nothing.

## Which sign-in the meter uses

The meter always runs on the PC's normal Claude sign-in, never on the saved chat token: a token
made by `claude setup-token` makes model requests only and cannot read plan usage, so the usage
helper is started without it (and strips the hand-over variable). When that normal sign-in lapses,
only the meter says to sign in; chats go on with their token.

## Cadence

The host reads by itself: on launch and every 10 minutes, or once an hour while chats bring both windows' figures. A failed read is tried again after 10
minutes, then 20, 40 and 60, because failures come in unbroken spells of half an hour to a few hours
and asking more often did not end one. Refresh reads at once, at most once per 60 s. A running Claude
worker is asked first (`read_usage`), and the helper is started only when none answers.

The figure itself can stand still for up to about an hour and then jump, so it never says that a
limit was just reached. The refusal does.

## Refusals

- A refused turn shuts its window, for every chat it is about, until the reset time it names, else the
  window's own reset, else for 30 minutes (`helm_core::plan_limits`). Nothing is sent to Claude then.
- It opens early when Claude takes a request a minute or more after the refusal, when a figure carries
  a new reset time, or when a figure read an hour or more after the refusal is under 90%.
- `clock.rs` answers when a chat the limit stopped may go on, and has those chats looked at when a
  window opens.

## Release builds

The helper is found beside the staged worker tree (`<resources>/helpers/usage`). `tauri.conf.json`
bundles it as a resource, with the titles and autocomplete helpers; a release build that lacks it
reports "Helm could not find its usage helper".
