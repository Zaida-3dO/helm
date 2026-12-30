//! Alerts from other programs, over HTTP, against a recording fake Bot API: who may post them, the
//! five levels, never twice, taken back, repeats, pictures, and what Helm is told.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use helm_hub::alerts::{AlertStore, TAKE_WITHIN_MS, WAKE_EVERY_MS};
use helm_hub::lines::Lines;
use helm_hub::mcp::Options;
use helm_hub::registry::Registry;
use helm_hub::relay::Upstream;
use helm_hub::server::{router, AppState};
use helm_hub::store::Store;
use helm_hub::telegram::{now_ms, ApiError, ApiFuture, Telegram, TelegramApi, TelegramConfig};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tower::ServiceExt;

const ALERTS: &str = "alert-token-0123456789abcdefghij";
const LINE: &str = "line-token-0123456789abcdefghijk";
const ANN: i64 = 1001;
const BEA: i64 = 2002;

/// How the fake Bot API answers a send.
#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Fine,
    /// It says no.
    Refuses,
    /// It was never reached.
    Away,
    /// It may have taken the message; the answer was lost.
    Loses,
    /// It takes longer than a sender waits, then answers.
    Slow,
    /// It will not show a picture of that shape as a photo.
    Shape,
}

struct Api {
    mood: Mutex<Mood>,
    /// Method, body or upload fields, in order.
    calls: Mutex<Vec<(String, Value)>>,
    next: Mutex<i64>,
}

impl Api {
    fn answer(&self, method: &str, body: Value) -> ApiFuture<'static> {
        let sends = method.starts_with("send");
        self.calls.lock().unwrap().push((method.to_owned(), body));
        let mood = *self.mood.lock().unwrap();
        let mut next = self.next.lock().unwrap();
        *next += i64::from(sends);
        let id = *next;
        let fail = |code: Option<i64>, why: &str| {
            Err(ApiError {
                code,
                description: why.into(),
            })
        };
        let result = match (method, mood) {
            ("getMe", _) => Ok(json!({ "id": 777, "username": "helper_bot" })),
            (_, Mood::Refuses) if sends => fail(Some(403), "Forbidden"),
            (_, Mood::Away) if sends => fail(None, "the Bot API could not be reached"),
            (_, Mood::Loses) if sends => fail(None, "stalled while waiting for the answer"),
            ("sendPhoto", Mood::Shape) => fail(Some(400), "Bad Request: PHOTO_INVALID_DIMENSIONS"),
            _ => Ok(json!({ "message_id": id })),
        };
        Box::pin(async move {
            if sends && mood == Mood::Slow {
                tokio::time::sleep(Duration::from_secs(9)).await;
            }
            result
        })
    }

    /// What was sent or changed since the last look: method, chat, text, whether it was silent,
    /// and the message it replies to or changes.
    fn said(&self) -> Vec<(String, i64, String, bool, Option<i64>)> {
        std::mem::take(&mut *self.calls.lock().unwrap())
            .into_iter()
            .filter(|(m, _)| m.starts_with("send") || m.starts_with("edit"))
            .map(|(m, b)| {
                let onto = b["message_id"]
                    .as_i64()
                    .or(b["reply_parameters"]["message_id"].as_i64());
                let text = b["text"].as_str().unwrap_or_default().to_owned();
                let silent = b["disable_notification"] == json!(true);
                (m, b["chat_id"].as_i64().unwrap(), text, silent, onto)
            })
            .collect()
    }

    fn mood(&self, mood: Mood) {
        *self.mood.lock().unwrap() = mood;
    }
}

impl TelegramApi for Api {
    fn call<'a>(&'a self, method: &'a str, body: Value) -> ApiFuture<'a> {
        self.answer(method, body)
    }

    fn upload<'a>(
        &'a self,
        method: &'a str,
        fields: &[(&'a str, &'a str)],
        file: (&'a str, &'a str, Vec<u8>),
    ) -> ApiFuture<'a> {
        let mut body = json!({ "text": format!("{} {} {}", file.0, file.1, file.2.len()) });
        for (k, v) in fields {
            body[*k] = serde_json::from_str(v).unwrap_or(json!(v));
        }
        self.answer(method, body)
    }
}

struct Hub {
    api: Arc<Api>,
    bot: Arc<Telegram>,
    lines: Arc<Lines>,
    app: axum::Router,
    ann: i64,
}

async fn hub(db: &Path) -> Hub {
    let mut reg = Registry::from_legacy_spec(
        &format!("sensors:{ALERTS}:alert,pc:{LINE}:relay+peer"),
        "Ann",
    )
    .unwrap();
    let ann = reg.ensure_person("Ann").unwrap().id;
    let bea = reg.ensure_person("Bea").unwrap().id;
    reg.ensure_person("Cy").unwrap();
    let registry = Arc::new(Mutex::new(reg));
    let lines = Arc::new(Lines::new(registry.clone()).0);
    let api = Arc::new(Api {
        mood: Mutex::new(Mood::Fine),
        calls: Mutex::default(),
        next: Mutex::new(0),
    });
    let cfg = TelegramConfig {
        token: Some("777:fake".into()),
        allowed: vec![ANN, BEA],
        people: vec![(ANN, "Ann".into()), (BEA, "Bea".into())],
        ..TelegramConfig::default()
    };
    let mut who = |name: &str| Ok(if name == "Ann" { ann } else { bea });
    let bot = Telegram::build(api.clone(), &lines, &cfg, ann, &mut who, &|b| b)
        .unwrap()
        .with_alerts(Arc::new(AlertStore::open(db).unwrap()));
    let bot = Arc::new(bot);
    bot.attach();
    bot.prime().await;
    let app = router(Arc::new(AppState::new(
        Store::open_in_memory().unwrap(),
        registry,
        Options {
            allow_mutate: false,
        },
        lines.clone(),
        Some(bot.clone()),
    )));
    api.said();
    Hub {
        api,
        bot,
        lines,
        app,
        ann,
    }
}

impl Hub {
    async fn ask(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status: StatusCode = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status.as_u16(),
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, body: Value) -> (u16, Value) {
        self.ask("POST", "/alert", ALERTS, body).await
    }

    async fn state_of(&self, body: Value) -> String {
        let (code, v) = self.post(body).await;
        assert_eq!(code, 200, "{v}");
        v["state"].as_str().unwrap().to_owned()
    }

    async fn withdraw(&self, id: &str) -> String {
        let (_, v) = self
            .ask("DELETE", &format!("/alert/{id}"), ALERTS, json!({}))
            .await;
        v["state"].as_str().unwrap().to_owned()
    }

    async fn hears(&self, from: i64, message: i64, text: &str) {
        let u = json!({ "update_id": message, "message": { "message_id": message,
            "from": { "id": from }, "chat": { "id": from, "type": "private" }, "text": text } });
        self.bot.on_update(&u, now_ms()).await;
    }

    /// Ann's PC comes up; `alerts`: it understands them.
    fn pc(&self, alerts: bool) -> UnboundedReceiver<String> {
        let client = {
            let reg = self.lines.registry().lock().unwrap();
            reg.authenticate(Some(&format!("Bearer {LINE}"))).unwrap()
        };
        let line = self.lines.line_for(&client);
        let (tx, rx) = mpsc::unbounded_channel();
        let generation = line.attach(tx);
        line.receive(
            generation,
            &json!({ "type": "device", "uid": "pc-1", "name": "Desk", "alerts": alerts })
                .to_string(),
        );
        rx
    }
}

fn frames(rx: &mut UnboundedReceiver<String>, kind: &str) -> Vec<Value> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|f| serde_json::from_str::<Value>(&f).unwrap())
        .filter(|f| f["type"] == kind)
        .collect()
}

fn temp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
async fn only_a_well_formed_alert_from_an_alert_token_for_this_bot_is_sent() {
    let dir = temp();
    let h = hub(&dir.path().join("hub.db")).await;
    let good = json!({ "id": "a", "to": "Ann", "level": "today", "text": "Bins out" });
    let with = |k: &str, v: Value| {
        let mut b = good.clone();
        b[k] = v;
        b
    };
    let rows = [
        (LINE, good.clone(), 403, "only an alert token"),
        ("no-such-token-0123456789abcdef", good.clone(), 401, "token"),
        (ALERTS, with("id", json!("")), 400, "id is missing"),
        (ALERTS, with("level", json!("loud")), 400, "level must be"),
        (ALERTS, with("text", json!(" ")), 400, "text is missing"),
        (
            ALERTS,
            with("text", json!("x".repeat(4000))),
            400,
            "longer than",
        ),
        (
            ALERTS,
            with("picture", json!({ "data": "%%" })),
            400,
            "did not arrive whole",
        ),
        (ALERTS, with("to", json!("Zed")), 404, "knows nobody"),
        (ALERTS, with("to", json!("Cy")), 409, "no linked Telegram"),
        (ALERTS, with("bot", json!("778")), 409, "another bot"),
        // Only a `message` may leave out who it is for, and it goes by the gate or not at all.
        (ALERTS, with("to", Value::Null), 400, "to is missing"),
        (
            ALERTS,
            json!({ "id": "m", "level": "message", "text": "Hi", "buzz": true }),
            400,
            "no buzz",
        ),
        (
            ALERTS,
            json!({ "id": "m", "to": "Bea", "level": "message", "text": "Hi" }),
            400,
            "needs asked",
        ),
        (
            ALERTS,
            json!({ "id": "m", "to": "everyone", "level": "message", "text": "Hi", "asked": " " }),
            400,
            "needs asked",
        ),
        (
            ALERTS,
            json!({ "id": "m", "level": "message", "text": "Hi", "asked": "x".repeat(301) }),
            400,
            "asked is longer",
        ),
    ];
    for (token, body, code, why) in rows {
        let (got, v) = h.ask("POST", "/alert", token, body).await;
        assert_eq!(got, code, "{why}: {v}");
        assert!(v["error"].as_str().unwrap().contains(why), "{v}");
    }
    assert_eq!(h.api.said(), vec![], "nothing refused was sent");
    // The right bot, by number or as text.
    assert_eq!(h.state_of(with("bot", json!("777"))).await, "sent");
    assert_eq!(h.state_of(with("bot", json!(777))).await, "sent");
    assert_eq!(h.api.said().len(), 1, "one name is one message");
    // A `message` goes to the token's own person unless it names another and says who asked.
    let rows = [
        ("m1", None, None, vec!["Ann"]),
        ("m2", Some("Ann"), None, vec!["Ann"]),
        (
            "m3",
            Some("Bea"),
            Some("Ann: tell Bea the bins are out"),
            vec!["Bea"],
        ),
        (
            "m4",
            Some("everyone"),
            Some("Ann: tell us all"),
            vec!["Ann", "Bea"],
        ),
    ];
    for (id, to, asked, people) in rows {
        let body = json!({ "id": id, "to": to, "level": "message", "text": "Hi", "asked": asked });
        for _ in 0..2 {
            let (code, v) = h.post(body.clone()).await;
            assert_eq!(code, 200, "{v}");
            let got: Vec<&str> = v["people"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["person"].as_str().unwrap())
                .collect();
            assert_eq!(got, people, "{id}");
        }
        let said = h.api.said();
        assert_eq!(said.len(), people.len(), "{id} went once to each");
        // With no PC to take it, a silent message.
        assert!(said.iter().all(|s| s.3), "{said:?}");
    }
    // The token opens nothing else.
    let (code, _) = h.ask("POST", "/mcp", ALERTS, json!({})).await;
    assert_eq!(code, 403);
}

#[tokio::test]
async fn an_alert_is_sent_once_and_its_sender_always_learns_what_became_of_it() {
    let dir = temp();
    let db = dir.path().join("hub.db");
    let h = hub(&db).await;
    let ask = |id: &str| json!({ "id": id, "to": "Ann", "level": "today", "text": "Bins out" });
    // The Bot API's mood, what the post answers, what taking it back answers, and the number of
    // sends after both and a second post of the same name.
    let rows = [
        (Mood::Fine, "sent", "sent", 1),
        (Mood::Refuses, "failed", "withdrawn", 1),
        (Mood::Away, "failed", "withdrawn", 1),
        (Mood::Loses, "unknown", "unknown", 1),
        // The sender's wait runs out first; asking again waits for the real outcome.
        (Mood::Slow, "unknown", "sent", 1),
    ];
    for (i, (mood, posted, taken_back, sends)) in rows.into_iter().enumerate() {
        let id = format!("a{i}");
        h.api.mood(mood);
        assert_eq!(h.state_of(ask(&id)).await, posted, "post {i}");
        assert_eq!(h.withdraw(&id).await, taken_back, "withdraw {i}");
        h.api.mood(Mood::Fine);
        assert_eq!(h.state_of(ask(&id)).await, taken_back, "again {i}");
        assert_eq!(h.api.said().len(), sends, "sends {i}");
    }
    // Taken back before it arrives: it never goes.
    assert_eq!(h.withdraw("late").await, "withdrawn");
    assert_eq!(h.state_of(ask("late")).await, "withdrawn");
    assert_eq!(h.api.said(), vec![]);
    // The names outlive a restart.
    let h = hub(&db).await;
    assert_eq!(h.state_of(ask("a0")).await, "sent");
    assert_eq!(h.api.said(), vec![]);
}

#[tokio::test]
async fn each_level_disturbs_as_much_as_it_should_and_says_a_thing_once() {
    let dir = temp();
    let h = hub(&dir.path().join("hub.db")).await;
    let say = |m: &str, chat, text: &str, silent, onto| {
        (m.to_owned(), chat, text.to_owned(), silent, onto)
    };
    let post = |id: &str, level: &str, more: Value| {
        let mut b =
            json!({ "id": id, "to": "Ann", "level": level, "text": "Washer done\nEmpty it" });
        for (k, v) in more.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let bold = "⚠️ <b>Washer done</b>\nEmpty it";
    // With no PC up, what could wait is a silent message.
    h.post(post("t1", "today", json!({}))).await;
    h.post(post("s1", "soon", json!({}))).await;
    h.post(post("n1", "note", json!({ "text": "All well" })))
        .await;
    assert_eq!(
        h.api.said(),
        vec![
            say("sendMessage", ANN, bold, false, None),
            say("sendMessage", ANN, "Washer done\nEmpty it", true, None),
            say("sendMessage", ANN, "All well", true, None),
        ]
    );
    // Still true: the newest message is changed in place; an older one, or one the person wrote
    // after, gets a short reply; `buzz` always replies aloud.
    let still = json!({ "onto": "t1", "again": "Still full" });
    h.post(post(
        "n2",
        "note",
        json!({ "onto": "n1", "text": "Not well" }),
    ))
    .await;
    h.post(post("t2", "today", still.clone())).await;
    h.hears(ANN, 50, "ok").await;
    h.api.said();
    h.post(post("t3", "today", json!({ "onto": "t2" }))).await;
    let loud = json!({ "onto": "t3", "again": "⚠️ Still full", "buzz": true });
    h.post(post("t4", "today", loud)).await;
    assert_eq!(
        h.api.said(),
        vec![
            say("sendMessage", ANN, "⚠️ <b>Washer done</b>", false, Some(4)),
            say("sendMessage", ANN, "⚠️ <b>Still full</b>", false, Some(6)),
        ]
    );

    // A picture: a photo when Telegram shows it, else a file.
    let picture = |mime: &str| json!({ "text": "Beach", "picture": { "name": "a/b.jpg", "mediaType": mime, "data": "AAAA" } });
    h.post(post("p1", "note", picture("image/jpeg"))).await;
    h.post(post("p2", "note", picture("image/heic"))).await;
    let sent = h.api.said();
    assert_eq!(
        sent.iter()
            .map(|s| (s.0.as_str(), s.2.as_str(), s.3))
            .collect::<Vec<_>>(),
        vec![
            ("sendPhoto", "b.jpg image/jpeg 3", true),
            ("sendDocument", "b.jpg image/heic 3", true)
        ]
    );
    // The caption keeps its markup; one too long for a caption follows as its own message.
    let long = "x".repeat(1100);
    let mut bold = picture("image/jpeg");
    bold["text"] = json!("<b>Beach</b>");
    h.post(post("p3", "note", bold)).await;
    assert_eq!(h.api.calls.lock().unwrap()[0].1["caption"], "<b>Beach</b>");
    h.api.said();
    let mut wordy = picture("image/jpeg");
    wordy["text"] = json!(long);
    h.post(post("p4", "note", wordy)).await;
    assert!(h.api.calls.lock().unwrap()[0].1["caption"].is_null());
    let sent: Vec<(String, String)> = h.api.said().into_iter().map(|s| (s.0, s.2)).collect();
    assert_eq!(sent[1], ("sendMessage".to_owned(), long));
    assert_eq!((sent.len(), sent[0].0.as_str()), (2, "sendPhoto"));
    // A shape Telegram will not show goes as a file.
    h.api.mood(Mood::Shape);
    assert_eq!(
        h.state_of(post("p5", "note", picture("image/jpeg"))).await,
        "sent"
    );
    let sent: Vec<String> = h.api.said().into_iter().map(|s| s.0).collect();
    assert_eq!(sent, ["sendPhoto", "sendDocument"]);
}

#[tokio::test]
async fn a_leak_wakes_everyone_until_someone_is_on_it() {
    let dir = temp();
    let db = dir.path().join("hub.db");
    let leak = |id: &str| json!({ "id": id, "to": "everyone", "level": "wake", "text": "Water under the sink" });
    let chats = |said: Vec<(String, i64, String, bool, Option<i64>)>| -> Vec<(String, i64, bool)> {
        let mut v: Vec<_> = said.into_iter().map(|s| (s.0, s.1, s.3)).collect();
        v.sort();
        v
    };
    let both = |m: &str| vec![(m.to_owned(), ANN, false), (m.to_owned(), BEA, false)];

    let h = hub(&db).await;
    let (_, v) = h.post(leak("l1")).await;
    assert_eq!(v["people"].as_array().unwrap().len(), 2, "{v}");
    let button = h.api.calls.lock().unwrap()[0].1["reply_markup"].clone();
    assert_eq!(button["inline_keyboard"][0][0]["text"], "I'm on it");
    assert_eq!(chats(h.api.said()), both("sendMessage"));
    // Nobody answers: three repeats, also across a restart, and no more.
    let mut now = now_ms();
    let mut h = h;
    for n in 0..5 {
        h.bot.tick_alerts(now + WAKE_EVERY_MS - 1000).await;
        assert_eq!(h.api.said(), vec![], "before its time ({n})");
        now += WAKE_EVERY_MS + 1000;
        if n == 1 {
            h = hub(&db).await;
        }
        h.bot.tick_alerts(now).await;
        let said = h.api.said();
        let want = if n < 3 { both("sendMessage") } else { vec![] };
        assert!(said
            .iter()
            .all(|s| s.2.contains("Nobody has answered") && s.4.is_some()));
        assert_eq!(chats(said), want, "repeat {n}");
    }

    // One person writes: it repeats for the other only. A tap ends it for all, and says who.
    let (_, v) = h.post(leak("l2")).await;
    let bea = v["people"][1]["messageId"].as_i64().unwrap();
    let data = h.api.calls.lock().unwrap()[1].1["reply_markup"]["inline_keyboard"][0][0]
        ["callback_data"]
        .clone();
    h.api.said();
    h.hears(ANN, 90, "what?").await;
    h.api.said();
    let soon = now_ms() + WAKE_EVERY_MS + 1000;
    h.bot.tick_alerts(soon).await;
    assert_eq!(
        chats(h.api.said()),
        vec![("sendMessage".to_owned(), BEA, false)]
    );
    let tap = |n: i64| {
        json!({ "update_id": n, "callback_query": { "id": "q", "data": data,
        "from": { "id": BEA }, "message": { "message_id": bea, "chat": { "id": BEA, "type": "private" } } } })
    };
    h.bot.on_update(&tap(91), now_ms()).await;
    let said = h.api.said();
    assert!(
        said.iter().all(|s| s.2.ends_with("→ Bea is on it")),
        "{said:?}"
    );
    // Bea's repeat loses its button with the two first messages.
    let mut closed = both("editMessageText");
    closed.push(("editMessageText".to_owned(), BEA, false));
    assert_eq!(chats(said), closed);
    h.bot.on_update(&tap(92), now_ms()).await;
    h.bot.tick_alerts(soon + 2 * WAKE_EVERY_MS).await;
    assert_eq!(h.api.said(), vec![]);

    // Said again after somebody was on it: once, with no button and no repeats.
    let mut again = leak("l2b");
    again["onto"] = json!("l2");
    again["again"] = json!("Still wet");
    again["buzz"] = json!(true);
    h.post(again).await;
    assert!(h
        .api
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|c| c.1["reply_markup"].is_null()));
    let said = h.api.said();
    assert!(
        said.iter().all(|s| s.2 == "⚠️ <b>Still wet</b>"),
        "{said:?}"
    );
    assert_eq!(chats(said), both("sendMessage"));
    h.bot.tick_alerts(now_ms() + 2 * WAKE_EVERY_MS).await;
    assert_eq!(h.api.said(), vec![]);

    // Somebody who unlinked their phone is left out, not counted as one it failed for.
    let pc = {
        let mut reg = h.lines.registry().lock().unwrap();
        reg.link_telegram(ANN, h.ann, None, "link").unwrap();
        reg.authenticate(Some(&format!("Bearer {LINE}"))).unwrap()
    };
    let unlink = Upstream::TgAdmin {
        id: json!("u1"),
        op: "unlink".into(),
        person_id: h.ann.to_string(),
    };
    let done = h.bot.answer_admin(&h.lines, pc.id, &unlink);
    assert_eq!(done["unlinked"], 1, "{done}");
    let (_, v) = h.post(leak("l3")).await;
    assert_eq!(v["state"], "sent", "{v}");
    assert_eq!(
        v["people"],
        json!([{ "person": "Bea", "state": "sent",
        "messageId": v["people"][0]["messageId"] }])
    );
}

#[tokio::test]
async fn helm_keeps_what_can_wait_and_learns_what_was_said() {
    let dir = temp();
    let h = hub(&dir.path().join("hub.db")).await;
    let soon = |id: &str| json!({ "id": id, "to": "Ann", "level": "soon", "text": "Low salt", "topic": "dishwasher" });
    // A PC that does not know alerts is not offered any.
    let mut old = h.pc(false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.state_of(soon("s0")).await, "sent");
    assert_eq!(frames(&mut old, "telegram_alert"), Vec::<Value>::new());
    h.api.said();

    let mut pc = h.pc(true);
    assert_eq!(h.state_of(soon("s1")).await, "kept");
    assert_eq!(h.state_of(soon("s2")).await, "kept");
    assert_eq!(h.state_of(soon("s3")).await, "kept");
    let offered = frames(&mut pc, "telegram_alert");
    assert_eq!(offered.len(), 3);
    assert_eq!(offered[0]["sent"], json!(false));
    assert_eq!(offered[0]["topic"], json!("dishwasher"));
    // The first is taken; the others are left, and go late. Taking back one a PC was offered
    // does not stop it: it may be on that PC's list already.
    let ack =
        helm_hub::relay::Upstream::TelegramAlertAck(offered[0]["id"].as_str().unwrap().into());
    h.bot.on_upstream(h.ann, 0, ack).await;
    assert_eq!(h.withdraw("s1").await, "kept");
    assert_eq!(h.withdraw("s2").await, "kept");
    assert_eq!(h.api.said(), vec![]);
    h.api.mood(Mood::Away);
    let mut now = now_ms() + TAKE_WITHIN_MS + 1000;
    h.bot.tick_alerts(now).await;
    assert_eq!(h.api.said().len(), 2, "the network is down");
    h.api.mood(Mood::Fine);
    now += TAKE_WITHIN_MS + 1000;
    h.bot.tick_alerts(now).await;
    h.bot.tick_alerts(now + TAKE_WITHIN_MS).await;
    assert_eq!(h.api.said().len(), 2, "they went once the network was back");

    // Word that something is over is never a message: it is offered until a PC takes it.
    let over = json!({ "id": "o", "to": "Ann", "level": "over", "topic": "dishwasher" });
    frames(&mut pc, "telegram_alert");
    assert_eq!(h.state_of(over).await, "kept");
    let first = frames(&mut pc, "telegram_alert");
    assert_eq!(first[0]["level"], json!("over"));
    now = now_ms() + TAKE_WITHIN_MS + 1000;
    h.bot.tick_alerts(now).await;
    let second = frames(&mut pc, "telegram_alert");
    assert_eq!(second.len(), 1, "offered again");
    let ack = helm_hub::relay::Upstream::TelegramAlertAck(second[0]["id"].as_str().unwrap().into());
    h.bot.on_upstream(h.ann, 0, ack).await;
    h.bot.tick_alerts(now + 2 * TAKE_WITHIN_MS).await;
    assert_eq!(frames(&mut pc, "telegram_alert"), Vec::<Value>::new());
    assert_eq!(h.api.said(), vec![]);

    // Ann's next message carries what she was told; once Helm has it, the one after does not.
    h.post(
        json!({ "id": "r", "to": "Ann", "level": "today", "text": "Feed the cat", "topic": "cat" }),
    )
    .await;
    let word = frames(&mut pc, "telegram_alert").pop().unwrap();
    assert_eq!(
        (&word["sent"], &word["topic"]),
        (&json!(true), &json!("cat"))
    );
    // A run of pictures does not push what was said out of what Helm is told.
    for n in 0..12 {
        h.post(
            json!({ "id": format!("ph{n}"), "to": "Ann", "level": "note",
            "picture": { "name": "a.jpg", "mediaType": "image/jpeg", "data": "AAAA" } }),
        )
        .await;
    }
    let mut sent = vec![];
    for (n, text) in [(60, "done"), (61, "thanks")] {
        h.hears(ANN, n, text).await;
        let f = frames(&mut pc, "telegram").pop().unwrap();
        assert_eq!(f["text"], json!(text));
        let ack = helm_hub::relay::Upstream::TelegramAck(f["id"].as_str().unwrap().into());
        h.bot.on_upstream(h.ann, 0, ack).await;
        sent.push(f["alerts"].clone());
    }
    let (pictures, said): (Vec<&Value>, Vec<&Value>) = sent[0]
        .as_array()
        .unwrap()
        .iter()
        .partition(|a| a["picture"] == "a.jpg");
    let topics: Vec<&Value> = said.iter().map(|a| &a["topic"]).collect();
    assert_eq!(pictures.len(), 10);
    assert_eq!(
        topics,
        vec!["dishwasher", "dishwasher", "dishwasher", "cat"]
    );
    assert_eq!(sent[1], Value::Null);

    // A `message` is offered with what the gate needs to know. A PC that does not know the level
    // never answers it, so it goes in silence.
    frames(&mut pc, "telegram_alert");
    h.api.said();
    let message = json!({ "id": "g", "level": "message", "text": "Dinner is ready",
        "asked": "Ann: tell me when it is" });
    assert_eq!(h.state_of(message).await, "kept");
    let offered = frames(&mut pc, "telegram_alert").pop().unwrap();
    assert_eq!(
        (&offered["level"], &offered["from"], &offered["asked"]),
        (
            &json!("message"),
            &json!("sensors"),
            &json!("Ann: tell me when it is")
        )
    );
    assert_eq!(h.api.said(), vec![]);
    h.bot.tick_alerts(now_ms() + TAKE_WITHIN_MS + 1000).await;
    assert_eq!(
        h.api.said(),
        vec![(
            "sendMessage".to_owned(),
            ANN,
            "Dinner is ready".to_owned(),
            true,
            None
        )]
    );
}
