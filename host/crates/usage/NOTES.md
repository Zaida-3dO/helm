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

- A chat's worker turns each `rate_limit_event` into a `plan_usage` line. Its `rateLimitType` is the
  window (`five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet`; `overage` is ignored),
  `resetsAt` is epoch **seconds**, and `utilization` is read as a fraction when it is 1 or less, else
  as a percent.
- **Unknown:** `utilization` appears only near a threshold, so most events carry a reset time and no
  number. The host never lets such a line wipe a number it holds for the same window.
- `status` says whether Claude took the request: `allowed` and `allowed_warning` do, `rejected` does
  not, unless the request went on paid extra usage (`isUsingOverage`, or `overageStatus` allowed).
  **Not observed:** these words come from the SDK's types, no refused request was recorded. The error
  text of the turn that ended at a limit is the second source, and any other word says nothing.
- **Unknown:** whether a 1% reading arrives as `0.01` or `1`. The worker treats 1 or less as a
  fraction, so a true 1% would show as 100% until the next control read (at most 10 minutes later).
  The live check compares the meter with a second, direct run of the usage
  helper to catch it.

## Which sign-in the meter uses

The meter always runs on the PC's normal Claude sign-in, never on the saved chat token: a token
made by `claude setup-token` makes model requests only and cannot read plan usage, so the usage
helper is started without it (and strips the hand-over variable). When that normal sign-in lapses,
only the meter says to sign in; chats go on with their token.

## Cadence

The host reads by itself: on launch and every 10 minutes. A failed read is tried again after 10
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
