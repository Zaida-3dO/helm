//! The wait host tools: `app_wait_for` (declare, list, cancel) and `app_background_result`, and
//! the worker's own [`SIGNED_IN_TOOL`], a wait its worker watched instead of the host.
//!
//! Both are the chat's root agent's only (a sub-agent's call is refused at the gate). A wait
//! grants nothing: it only says when to be woken.

use crate::model::{
    file_state, Target, Wait, MAX_NOTE, MAX_PER_CHAT, MAX_TIMEOUT_SECS, MIN_TIMEOUT_SECS,
};
use crate::probes::canonical_pr_url;
use crate::service::WaitsService;
use crate::store::AddError;
use helm_hosttools::{Condition, HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};

/// The worker's tool that wakes its chat when the person is through a sign-in it was waiting for:
/// the worker sees their browser tab, the host does not.
pub const SIGNED_IN_TOOL: &str = "app_browser_signed_in";

fn refuse(m: impl Into<String>) -> ToolError {
    ToolError::refused(m)
}

fn service(ctx: &ToolCtx) -> Result<std::sync::Arc<WaitsService>, ToolError> {
    ctx.services
        .get::<WaitsService>()
        .ok_or_else(|| refuse("Waits are not available here."))
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}

fn iso(ms: i64) -> Value {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| json!(d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        .unwrap_or(Value::Null)
}

fn summary(w: &Wait) -> Value {
    json!({
        "waitId": w.id,
        "kind": w.target.kind(),
        "target": w.target.describe(),
        "note": w.note,
        "expiresAt": iso(w.expires_at),
    })
}

/// A pull request target from `url`, or `repo` + `number` (+ `host`).
fn pr_url(a: &Value) -> Result<String, ToolError> {
    if let Some(u) = str_arg(a, "url") {
        let rest = u
            .trim()
            .strip_prefix("https://")
            .ok_or_else(|| refuse("url must be an https://github.com pull request address."))?;
        let mut it = rest.split('/');
        let (host, owner, name, pull, num) =
            (it.next(), it.next(), it.next(), it.next(), it.next());
        return match (
            host,
            owner,
            name,
            pull,
            num.and_then(|n| n.parse::<u64>().ok()),
            it.next(),
        ) {
            (Some(h), Some(o), Some(n), Some("pull"), Some(num), None) => {
                canonical_pr_url(h, &format!("{o}/{n}"), num).map_err(refuse)
            }
            _ => Err(refuse(
                "url must look like https://github.com/owner/name/pull/123.",
            )),
        };
    }
    let repo = str_arg(a, "repo")
        .ok_or_else(|| refuse("A pull request needs url, or repo and number."))?;
    let number = a
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| refuse("number is required with repo."))?;
    canonical_pr_url(str_arg(a, "host").unwrap_or("github.com"), repo, number).map_err(refuse)
}

/// An absolute path on this PC (`C:\work\x`) or on a share (`\\server\share\x`), with no `..`
/// part. The `\\?\` and `\\.\` forms are refused: they skip the system's own path checks.
fn file_path_ok(path: &str) -> bool {
    let norm = path.replace('/', "\\");
    if path.len() > 1000 || norm.split('\\').any(|part| part == "..") {
        return false;
    }
    match norm.strip_prefix("\\\\") {
        Some(rest) => {
            let mut parts = rest.split('\\');
            let (server, share) = (parts.next(), parts.next());
            !matches!(server, None | Some("" | "?" | ".")) && !share.unwrap_or_default().is_empty()
        }
        None => std::path::Path::new(path).is_absolute(),
    }
}

/// The target the arguments name, checked against what exists right now.
fn target(ctx: &ToolCtx, svc: &WaitsService, a: &Value) -> Result<Target, ToolError> {
    let kind = str_arg(a, "kind").ok_or_else(|| refuse("kind is required."))?;
    match kind {
        "chat_idle" => {
            let id = str_arg(a, "chatId").ok_or_else(|| refuse("chatId is required."))?;
            if id == ctx.caller_chat_id {
                return Err(refuse("A chat cannot wait for itself."));
            }
            if svc.probes().chat(id).map_err(refuse)?.is_none() {
                return Err(refuse("There is no chat with that id."));
            }
            Ok(Target::ChatIdle {
                chat_id: id.to_owned(),
            })
        }
        "process" => {
            let pid = a
                .get("pid")
                .and_then(Value::as_u64)
                .filter(|p| *p > 0 && *p <= u32::MAX as u64)
                .ok_or_else(|| refuse("pid must be a process id."))? as u32;
            if !matches!(
                svc.probes().process(pid),
                crate::model::ProcessObs::Alive(_)
            ) {
                return Err(refuse(
                    "That process is not running (it may already have exited).",
                ));
            }
            Ok(Target::Process { pid })
        }
        "file" => {
            let path = str_arg(a, "path").ok_or_else(|| refuse("path is required."))?;
            if !file_path_ok(path) {
                return Err(refuse(
                    "path must be an absolute path on this PC or a share, with no '..' part.",
                ));
            }
            Ok(Target::File {
                path: path.to_owned(),
            })
        }
        "pr_checks" => Ok(Target::PrChecks { url: pr_url(a)? }),
        "pr_review" => Ok(Target::PrReview { url: pr_url(a)? }),
        "board_item" => Err(refuse(
            "Waiting on a board item is not available in this version of Helm. Use chat_idle, \
             process, file, pr_checks or pr_review, or check the item yourself on your next turn.",
        )),
        _ => Err(refuse(
            "kind is chat_idle, process, file, pr_checks or pr_review.",
        )),
    }
}

async fn declare(ctx: &ToolCtx, svc: std::sync::Arc<WaitsService>, a: &Value) -> ToolResult {
    let target = target(ctx, &svc, a)?;
    let secs = a
        .get("timeoutSeconds")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            refuse(format!(
                "timeoutSeconds is required: {MIN_TIMEOUT_SECS} to {MAX_TIMEOUT_SECS}."
            ))
        })?;
    if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs) {
        return Err(refuse(format!(
            "timeoutSeconds must be {MIN_TIMEOUT_SECS} to {MAX_TIMEOUT_SECS} (a minute to a day)."
        )));
    }
    let note = match str_arg(a, "note").map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if n.chars().count() > MAX_NOTE => {
            return Err(refuse(format!("note is at most {MAX_NOTE} characters.")))
        }
        n => n.map(str::to_owned),
    };
    let now = helm_core::now_ms();
    let mut state = json!({});
    // Baselines are taken now, so "changed" means changed since the agent declared.
    match &target {
        Target::File { path } => {
            // A path that cannot be looked at now has no baseline: the first real look would
            // become one, and a change in the meantime would be missed.
            let seen = svc.probes().file(path).ok_or_else(|| {
                refuse(
                    "Helm cannot look at that path right now (the folder or share is not \
                     reachable). Try again when it is.",
                )
            })?;
            state["file"] = file_state(&seen);
        }
        Target::ChatIdle { chat_id } => {
            let busy = svc
                .probes()
                .chat(chat_id)
                .ok()
                .flatten()
                .is_some_and(|c| c.busy);
            state["seenBusy"] = json!(busy);
        }
        Target::PrChecks { url } | Target::PrReview { url } => {
            // A read now proves `gh` is there and signed in, and that the pull request exists.
            let probes = svc.clone();
            let u = url.clone();
            let obs = tokio::task::spawn_blocking(move || probes.probes().pr(&u))
                .await
                .map_err(|e| ToolError::maybe(format!("The wait failed: {e}")))?
                .map_err(refuse)?;
            if matches!(target, Target::PrReview { .. }) {
                state["review"] =
                    json!({"decision": obs.review_decision, "count": obs.review_count});
            }
        }
        Target::Process { pid } => {
            // The start time tells this process from a later one given the same id.
            if let crate::model::ProcessObs::Alive(Some(started)) = svc.probes().process(*pid) {
                state["started"] = json!(started);
            }
        }
    }
    let w = Wait {
        id: uuid::Uuid::new_v4().to_string(),
        chat_id: ctx.caller_chat_id.clone(),
        target,
        note,
        created_at: now,
        expires_at: now + secs * 1000,
        state,
    };
    match svc
        .declare(&w)
        .map_err(|e| ToolError::maybe(e.to_string()))?
    {
        Ok(()) => Ok(json!({"waitId": w.id, "expiresAt": iso(w.expires_at)})),
        Err(AddError::ChatFull) => Err(refuse(format!(
            "This chat already has {MAX_PER_CHAT} open waits. Cancel one (action cancel) or wait for one to finish."
        ))),
        Err(AddError::AppFull) => Err(refuse(
            "Helm already has the most waits it will watch at once. Try again later.",
        )),
        Err(AddError::NoChat) => Err(refuse("This chat no longer exists.")),
    }
}

async fn wait_for(ctx: ToolCtx, a: Value) -> ToolResult {
    let svc = service(&ctx)?;
    match str_arg(&a, "action").unwrap_or("wait") {
        "wait" => declare(&ctx, svc, &a).await,
        "list" => {
            let waits = svc
                .list(Some(&ctx.caller_chat_id))
                .map_err(|e| ToolError::refused(e.to_string()))?;
            Ok(json!({"waits": waits.iter().map(summary).collect::<Vec<_>>()}))
        }
        "cancel" => {
            let id = str_arg(&a, "waitId").ok_or_else(|| refuse("waitId is required."))?;
            let done = svc
                .cancel(id, Some(&ctx.caller_chat_id))
                .map_err(|e| ToolError::maybe(e.to_string()))?;
            Ok(json!({"cancelled": done}))
        }
        _ => Err(refuse("action is wait, list or cancel.")),
    }
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::write(
            "app_wait_for",
            format!(
                "Declare a wait, then end your turn: Helm watches the target without using the \
                 model and sends this chat exactly one message when it finishes, changes, dies or \
                 times out (outcome timeout). Use this instead of sleeping, polling or re-reading \
                 output in a loop. Kinds: chat_idle (chatId: another chat's turn ends, it stops or \
                 errors), process (pid, a Windows process id: it exits), file (path, absolute, on this PC or on a \
                 share such as \\\\server\\share\\x.txt: it appears, changes or is removed; a \
                 share that cannot be reached never counts as removed), pr_checks and pr_review (url, or repo owner/name and number: a github.com \
                 pull request, read through the gh tool). timeoutSeconds is required, 60 to \
                 {MAX_TIMEOUT_SECS}. note (optional) is returned to you in the message. At most \
                 {MAX_PER_CHAT} open waits per chat. action list shows this chat's open waits; \
                 action cancel with waitId cancels one. A wait grants you nothing: act on the \
                 outcome within your own permissions. Stopping or archiving this chat cancels its \
                 waits; a fired or cancelled wait never fires again. A chat_idle wait on a chat \
                 that rolls over follows to the session the chat carries on in and keeps waiting; \
                 its result names both sessions. A chat idle while children or waits of its own \
                 are working is treated as still working and keeps the wait waiting; so is a chat \
                 whose turn ended while a background shell command or sub-agent of its own \
                 still runs, and a timeout then says those jobs were still running. A chat \
                 already idle with a closed turn is answered at once with outcome idle; a brand-\
                 new chat keeps the short grace first. The result says idleWithoutWait when the \
                 chat ended its last turn without reporting: steer it to report or to set a \
                 wait."
            ),
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["wait", "list", "cancel"]},
                    "kind": {"type": "string", "enum": ["chat_idle", "process", "file", "pr_checks", "pr_review"]},
                    "chatId": {"type": "string", "minLength": 36, "maxLength": 36},
                    "pid": {"type": "integer", "minimum": 1},
                    "path": {"type": "string", "maxLength": 1000},
                    "url": {"type": "string", "maxLength": 200},
                    "repo": {"type": "string", "maxLength": 200},
                    "number": {"type": "integer", "minimum": 1},
                    "host": {"type": "string", "maxLength": 100},
                    "timeoutSeconds": {"type": "integer", "minimum": MIN_TIMEOUT_SECS, "maximum": MAX_TIMEOUT_SECS},
                    "note": {"type": "string", "maxLength": MAX_NOTE},
                    "waitId": {"type": "string", "maxLength": 64}
                },
                "additionalProperties": false
            }),
        )
        // The handler reads GitHub before it writes, so it must not hold the app-wide lock.
        .self_locking()
        .timeout_ms(30_000),
        wait_for,
    )
    .blocking(
        ToolSpec::read(
            "app_background_result",
            "Read the result of one of Helm's tool calls that Helm moved to the background. A \
             call to Helm's tools (or an MCP tool through Helm) that runs for more than about 30 \
             seconds, or that holds back a message the user sent while you work, is answered \
             early with state \"background\" and a callId, and keeps running. Do not call that \
             tool again: pass the callId here. A finished call returns its result; a running one \
             is waited on for up to 20 seconds, then reported as still running, so carry on and \
             ask again later. With no callId it lists the calls Helm still holds. Results are kept \
             30 minutes after a call finishes and 10 minutes after they are read. Only the chat's \
             own agent can use it.",
            json!({
                "type": "object",
                "properties": {"callId": {"type": "string", "maxLength": 128}},
                "additionalProperties": false
            }),
        ),
        // The chat's worker answers this tool itself, from the calls it moved; a call that
        // reaches the host comes from a chat whose worker holds no such store.
        |_ctx: &ToolCtx, _a| {
            Err(refuse(
                "This chat has no calls in the background, so there is no result to read. Read \
                 the command's output where you started it, and use app_wait_for to be woken \
                 when something long finishes.",
            ))
        },
    );
    r.async_tool(
        ToolSpec::write(
            SIGNED_IN_TOOL,
            "Worker-only: says the person finished the sign-in this chat asked for in their browser. Chats and agents never see this tool.",
            json!({
                "type": "object",
                "properties": {"site": {"type": "string", "maxLength": 253}},
                "required": ["site"],
                "additionalProperties": false
            }),
        )
        .when(Condition::Worker),
        signed_in,
    );
}

async fn signed_in(ctx: ToolCtx, a: Value) -> ToolResult {
    let rt = ctx
        .services
        .get::<helm_chats::ChatRuntime>()
        .ok_or_else(|| refuse("Chats are not available here."))?;
    let site = str_arg(&a, "site").unwrap_or_default();
    let text = format!(
        "[Helm] The user has signed in: their browser tab has moved on to {site}. Call browser_sign_in with action \"done\" on that tab's lease and carry on. If the page still asks for a sign-in, ask them again."
    );
    // The question about the sign-in is answered, so it leaves their list.
    let _ = ctx
        .op("attention_address", json!({"chatId": ctx.caller_chat_id}))
        .await;
    let chat = ctx.caller_chat_id.clone();
    let id = uuid::Uuid::new_v4().to_string();
    let sent = tokio::task::spawn_blocking(move || {
        helm_chats::submit::host_send(
            &rt,
            helm_chats::submit::HostSend {
                chat_id: &chat,
                submission_id: &id,
                text: &text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
    })
    .await
    .map_err(|e| refuse(e.to_string()))?
    .map_err(|e| refuse(e.message))?;
    Ok(json!({"delivered": sent.delivered}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChatObs, Check, PrObs};
    use crate::probes::Probes;
    use crate::testkit::Fake;
    use helm_core::db::{Database, MigrationRegistry};
    use helm_hosttools::dispatch::{Caller, CallerBinding, ChatRequest};
    use helm_hosttools::HostTools;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn declaring_listing_and_cancelling_waits_follow_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        crate::register_migrations(&mut reg);
        let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
        let me = "11111111-1111-1111-1111-111111111111";
        let other = "22222222-2222-2222-2222-222222222222";
        // An archived session of a roll over: a wait may be declared on it; the watcher
        // follows it to the session that carries on.
        let older = "44444444-4444-4444-4444-444444444444";
        // A chat idle behind its own helpers: declaring on it is fine; the watcher waits
        // for the helpers rather than for the turn that has already ended.
        let helpers = "55555555-5555-5555-5555-555555555555";
        db.write(|tx| {
            tx.execute("INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 1)", [])?;
            for id in [me, other, older, helpers] {
                tx.execute(
                    "INSERT INTO chats(id, project_id, created_at, updated_at) VALUES (?1, 'p', 1, 1)",
                    [id],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let probes = Arc::new(Fake::default());
        probes.chats.lock().unwrap().insert(
            other.into(),
            ChatObs {
                archived: false,
                busy: true,
                stopped: false,
                error: None,
                rolls_to: None,
                helpers: false,
                background_jobs: 0,
                finished_turn: false,
                unreported: false,
            },
        );
        probes.chats.lock().unwrap().insert(
            older.into(),
            ChatObs {
                archived: true,
                busy: false,
                stopped: false,
                error: None,
                rolls_to: Some(other.into()),
                helpers: false,
                background_jobs: 0,
                finished_turn: false,
                unreported: false,
            },
        );
        probes.chats.lock().unwrap().insert(
            helpers.into(),
            ChatObs {
                archived: false,
                busy: false,
                stopped: false,
                error: None,
                rolls_to: None,
                helpers: true,
                background_jobs: 0,
                finished_turn: true,
                unreported: false,
            },
        );
        let svc = Arc::new(WaitsService::new(
            db.clone(),
            probes.clone() as Arc<dyn Probes>,
        ));
        let mut services = helm_ipc::Services::new();
        services.insert(db.clone());
        services.insert(svc.clone());
        let services = Arc::new(services);
        let mut r = HostToolRegistry::new();
        register_host_tools(&mut r);
        let tools = HostTools::new(Arc::new(r));
        let call = |name: &str, args: Value| {
            let (tools, services) = (&tools, services.clone());
            let req = ChatRequest {
                id: uuid::Uuid::new_v4().to_string(),
                operation: name.into(),
                args,
                caller: Some(CallerBinding {
                    child: false,
                    tool_call_id: None,
                }),
            };
            let caller = Caller {
                chat_id: me.into(),
                restricted: None,
            };
            async move {
                tools
                    .call(services, Arc::new(helm_ipc::NullSink), &caller, &req)
                    .await
            }
        };
        let wait = |extra: Value| {
            let mut a = json!({"timeoutSeconds": 600});
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            a
        };

        // Refusals: each says why and creates nothing.
        for (args, why) in [
            (
                wait(json!({"kind": "chat_idle", "chatId": me})),
                "cannot wait for itself",
            ),
            (
                wait(
                    json!({"kind": "chat_idle", "chatId": "33333333-3333-3333-3333-333333333333"}),
                ),
                "no chat",
            ),
            (
                json!({"kind": "chat_idle", "chatId": other}),
                "timeoutSeconds is required",
            ),
            (
                wait(json!({"kind": "chat_idle", "chatId": other, "timeoutSeconds": 59})),
                "a minute to a day",
            ),
            (
                wait(json!({"kind": "chat_idle", "chatId": other, "timeoutSeconds": 86401})),
                "a minute to a day",
            ),
            (
                wait(json!({"kind": "file", "path": "relative/x"})),
                "absolute",
            ),
            (
                wait(json!({"kind": "file", "path": "\\\\?\\C:\\work\\x.txt"})),
                "absolute path on this PC or a share",
            ),
            (
                wait(json!({"kind": "file", "path": "\\\\.\\pipe\\x"})),
                "absolute path on this PC or a share",
            ),
            (
                wait(json!({"kind": "file", "path": "\\\\host"})),
                "absolute path on this PC or a share",
            ),
            (
                wait(json!({"kind": "file", "path": "\\\\host\\share\\..\\x.txt"})),
                "no '..'",
            ),
            (
                wait(json!({"kind": "file", "path": "C:/work/../x.txt"})),
                "no '..'",
            ),
            (wait(json!({"kind": "board_item"})), "not available"),
            (
                wait(json!({"kind": "pr_checks", "url": "https://gitlab.com/o/r/pull/1"})),
                "github.com",
            ),
            (
                wait(json!({"kind": "pr_checks", "repo": "o/r", "number": 3})),
                "offline",
            ),
        ] {
            let r = call("app_wait_for", args.clone()).await;
            assert_eq!(r["ok"], false, "{args}");
            assert!(r["error"].as_str().unwrap().contains(why), "{args}: {r}");
        }
        assert!(svc.list(None).unwrap().is_empty());

        // A path that cannot be looked at (a share that is down) gets no wait, since there is no
        // baseline to compare with.
        probes.unreachable.store(true, Ordering::SeqCst);
        let r = call(
            "app_wait_for",
            wait(json!({"kind": "file", "path": "\\\\host\\share\\x.txt"})),
        )
        .await;
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("cannot look"), "{r}");
        probes.unreachable.store(false, Ordering::SeqCst);
        assert!(svc.list(None).unwrap().is_empty());

        // Declaring: a chat, a file, and a pull request once `gh` can read it.
        *probes.pr_ok.lock().unwrap() = Some(PrObs {
            state: "OPEN".into(),
            review_decision: "".into(),
            review_count: 0,
            latest_review: None,
            checks: vec![Check {
                name: "build".into(),
                done: false,
                failed: false,
            }],
        });
        let mut ids = vec![];
        for args in [
            wait(json!({"kind": "chat_idle", "chatId": other, "note": "the reviewer"})),
            // Declaring on a session archived by a roll over is allowed: the watcher follows
            // it to the session that carries on.
            wait(json!({"kind": "chat_idle", "chatId": older, "note": "an archived session"})),
            // As is declaring on a chat idle behind its own helpers: the wait waits for the
            // helpers rather than for the turn that already ended.
            wait(json!({"kind": "chat_idle", "chatId": helpers, "note": "behind helpers"})),
            wait(json!({"kind": "file", "path": "C:/work/a..b.txt"})),
            wait(json!({"kind": "pr_checks", "repo": "o/r", "number": 3})),
            wait(json!({"kind": "file", "path": "\\\\host\\share\\x.txt"})),
        ] {
            let r = call("app_wait_for", args).await;
            assert_eq!(r["ok"], true, "{r}");
            assert!(r["result"]["expiresAt"].as_str().unwrap().ends_with('Z'));
            ids.push(r["result"]["waitId"].as_str().unwrap().to_owned());
        }
        let r = call("app_wait_for", json!({"action": "list"})).await;
        let listed = r["result"]["waits"].as_array().unwrap();
        assert_eq!(listed.len(), 6);
        assert_eq!(listed[0]["note"], "the reviewer");
        assert_eq!(listed[1]["target"], format!("chat {older}"));
        assert_eq!(listed[2]["target"], format!("chat {helpers}"));
        assert_eq!(listed[3]["target"], "file C:/work/a..b.txt");
        assert_eq!(
            listed[4]["target"],
            "the checks on https://github.com/o/r/pull/3"
        );
        assert_eq!(listed[5]["target"], "file \\\\host\\share\\x.txt");
        // The chat that was busy when declared is remembered as seen working; a chat idle
        // behind its helpers is not — the watcher learns that from the next sweep.
        assert_eq!(svc.list(None).unwrap()[0].state["seenBusy"], true);
        let behind = svc
            .list(None)
            .unwrap()
            .into_iter()
            .find(|w| w.note.as_deref() == Some("behind helpers"))
            .unwrap();
        assert_eq!(behind.state["seenBusy"], false);

        // Cancel: once, and only your own.
        let r = call(
            "app_wait_for",
            json!({"action": "cancel", "waitId": ids[0]}),
        )
        .await;
        assert_eq!(r["result"]["cancelled"], true);
        let r = call(
            "app_wait_for",
            json!({"action": "cancel", "waitId": ids[0]}),
        )
        .await;
        assert_eq!(r["result"]["cancelled"], false);
        assert_eq!(svc.list(None).unwrap().len(), 5);

        // Background results come from the chat's worker; a call that reaches the host has none.
        let r = call("app_background_result", json!({"callId": "tu_1"})).await;
        assert_eq!(r["ok"], false);
        assert!(r["error"]
            .as_str()
            .unwrap()
            .contains("no calls in the background"));
    }

    /// The sign-in wake: a chat's worker reports that the person finished the sign-in the chat
    /// asked for in their browser, and the chat wakes with a note naming the site. The note is
    /// stored and counts as delivered; the chat reads it on its next run. The worker's watching
    /// of the tab is in worker/src/mcp/bridge.ts; this is the host half of the wake.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sign_in_wakes_the_chat_with_a_note_naming_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        crate::register_migrations(&mut reg);
        helm_chats::register_migrations(&mut reg);
        let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
        let chat = "66666666-6666-6666-6666-666666666666";
        db.write(|tx| {
            tx.execute(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO chats(id, project_id, created_at, updated_at) VALUES (?1, 'p', 1, 1)",
                [chat],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let profile_dir = dir.path().join("prof");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let rt = Arc::new(helm_chats::ChatRuntime::new(
            db.clone(),
            Arc::new(helm_chats::clock::Clock::new(0)),
            Arc::new(helm_ipc::NullSink),
            Arc::new(helm_chats::ProcessSpawner::new(
                profile_dir.clone(),
                profile_dir.display().to_string(),
                false,
                None,
            )),
            helm_chats::RuntimeConfig {
                profile_dir,
                limits: Default::default(),
            },
            tokio::runtime::Handle::current(),
        ));
        let mut services = helm_ipc::Services::new();
        services.insert(db.clone());
        services.insert(rt);
        let services = Arc::new(services);
        let mut r = HostToolRegistry::new();
        register_host_tools(&mut r);
        let tools = HostTools::new(Arc::new(r));
        let req = ChatRequest {
            id: uuid::Uuid::new_v4().to_string(),
            operation: SIGNED_IN_TOOL.into(),
            args: json!({"site": "shop.example"}),
            caller: Some(CallerBinding {
                child: false,
                tool_call_id: None,
            }),
        };
        let caller = Caller {
            chat_id: chat.into(),
            restricted: None,
        };
        let out = tools
            .call(services, Arc::new(helm_ipc::NullSink), &caller, &req)
            .await;
        assert_eq!(out["ok"], json!(true), "{out}");
        assert_eq!(
            out["result"]["delivered"],
            json!(true),
            "the stored wake note counts as delivered: {out}"
        );
        let texts: Vec<String> = db
            .write(|tx| {
                let mut stmt = tx.prepare("SELECT text FROM submissions WHERE chat_id = ?1")?;
                let rows = stmt
                    .query_map([chat], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, rusqlite::Error>(rows)
            })
            .unwrap();
        assert_eq!(texts.len(), 1, "exactly one wake note: {texts:?}");
        assert!(texts[0].contains("shop.example"), "{}", texts[0]);
        assert!(texts[0].contains("signed in"), "{}", texts[0]);
    }
}
