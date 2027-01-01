//! fal.ai: prices, a file up, a request into its queue, and the finished file down.
//!
//! Only [`submit`] can cost money, and it is called once per item, ever. Every other call may be
//! made again. Addresses fal gives are used as given, after a check that they are fal's own.

use crate::net::{self, Bases};
use crate::store::Ticket;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

const CALL: Duration = Duration::from_secs(60);
const ASK: Duration = Duration::from_secs(20);
const TRANSFER: Duration = Duration::from_secs(20 * 60);
const MAX_ANSWER: u64 = 4 * 1024 * 1024;
const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
/// How long fal keeps what goes up and what it makes: long enough for a PC that was off over a
/// weekend to fetch a clip it paid for.
const KEEP: &str = "{\"expiration_duration_seconds\":259200}";

const UNREACHABLE: &str = "fal.ai could not be reached.";

/// A request that did not go through, and whether it may be charged all the same.
#[derive(Debug, PartialEq, Eq)]
pub struct NotSent {
    pub message: String,
    pub maybe_charged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Making,
    Completed,
    /// It ended without a result, which fal does not charge for.
    Failed(String),
}

/// Why a question about a request had no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Worth asking again.
    Passing(String),
    /// fal answered no, with this status.
    Refused(u16, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancelled {
    Yes,
    /// It was finished already, so the file is there and paid for.
    TooLate,
    Unknown,
}

fn bearer(key: &str) -> String {
    format!("Key {key}")
}

struct Answer {
    status: u16,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn says(&self, key: &str) -> String {
        match (self.status, net::message_of(&self.body, key)) {
            (401, _) => "fal.ai did not accept the key. Save it again in Settings > Pay as you go."
                .to_owned(),
            (_, Some(m)) => format!("fal.ai: {m}"),
            (403, None) => "fal.ai refused this. The account may be out of credit.".to_owned(),
            (s, None) => format!("fal.ai answered with an error ({s})."),
        }
    }
}

fn read(mut res: ureq::http::Response<ureq::Body>) -> Result<Answer, ureq::Error> {
    let status = res.status().as_u16();
    let body = res
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER)
        .read_to_string()?;
    Ok(Answer { status, body })
}

fn get(url: &str, key: &str) -> Result<Answer, Trouble> {
    net::agent(ASK)
        .get(url)
        .header("Authorization", &bearer(key))
        .call()
        .and_then(read)
        .map_err(|_| Trouble::Passing(UNREACHABLE.to_owned()))
}

/// What fal charges this key for one unit of each endpoint.
///
/// Costs nothing, so it is also how a key is tried.
pub fn prices(
    bases: &Bases,
    key: &str,
    endpoints: &[&str],
) -> Result<HashMap<String, f64>, Trouble> {
    let url = format!(
        "{}/models/pricing?endpoint_id={}",
        bases.fal_api,
        endpoints.join(",")
    );
    let a = get(&url, key)?;
    settled(&a, key)?;
    Ok(a.json()["prices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["currency"].as_str().is_none_or(|c| c == "USD"))
        .filter_map(|p| {
            let usd = p["unit_price"].as_f64().filter(|n| *n > 0.0)?;
            Some((p["endpoint_id"].as_str()?.to_owned(), usd))
        })
        .collect())
}

/// Put one file where fal's models can read it. Costs nothing.
pub fn upload(
    bases: &Bases,
    key: &str,
    file: &Path,
    name: &str,
    mime: &str,
) -> Result<String, String> {
    let given = net::agent(CALL)
        .post(format!(
            "{}/storage/upload/initiate?storage_type=fal-cdn-v3",
            bases.fal_rest
        ))
        .header("Authorization", &bearer(key))
        .header("Content-Type", "application/json")
        .header("X-Fal-Object-Lifecycle", KEEP)
        .send(json!({"content_type": mime, "file_name": name}).to_string())
        .and_then(read)
        .map_err(|_| UNREACHABLE.to_owned())?;
    if !(200..300).contains(&given.status) {
        return Err(given.says(key));
    }
    let v = given.json();
    let (Some(at), Some(to)) = (v["file_url"].as_str(), v["upload_url"].as_str()) else {
        return Err("fal.ai gave no place for the file.".to_owned());
    };
    if !bases.is_upload(to) || !bases.is_upload(at) {
        return Err("fal.ai gave a place for the file that Helm does not trust.".to_owned());
    }
    let unread = |_| "The copied file could not be read.".to_owned();
    let from = File::open(file).map_err(unread)?;
    let size = from.metadata().map_err(unread)?.len();
    // The address itself lets its holder write there: the key is not sent to it.
    let put = net::agent(TRANSFER)
        .put(to)
        .header("Content-Type", mime)
        .header("Content-Length", &size.to_string())
        .send(from)
        .map_err(|_| "A file could not be sent to fal.ai.".to_owned())?;
    if !put.status().is_success() {
        return Err(format!(
            "fal.ai did not take a file ({}).",
            put.status().as_u16()
        ));
    }
    Ok(at.to_owned())
}

/// Ask for one clip or picture. The one call that costs money: never made twice for an item.
pub fn submit(bases: &Bases, key: &str, endpoint: &str, body: &Value) -> Result<Ticket, NotSent> {
    let lost = || {
        NotSent {
        message: "The line to fal.ai was lost while it was being asked, so this may have been charged. Helm does not ask again by itself.".to_owned(),
        maybe_charged: true,
    }
    };
    let sent = net::agent(CALL)
        .post(format!("{}/{endpoint}", bases.fal_queue))
        .header("Authorization", &bearer(key))
        .header("Content-Type", "application/json")
        .header("X-Fal-Object-Lifecycle-Preference", KEEP)
        .send(body.to_string())
        .map_err(|e| {
            if net::never_sent(&e) {
                NotSent {
                    message: UNREACHABLE.to_owned(),
                    maybe_charged: false,
                }
            } else {
                lost()
            }
        })?;
    let a = read(sent).map_err(|_| lost())?;
    match a.status {
        200..=299 => {
            let v = a.json();
            let url = |k: &str| {
                v[k].as_str()
                    .filter(|u| bases.is_queue(u))
                    .map(str::to_owned)
            };
            match (url("status_url"), url("response_url"), url("cancel_url")) {
                (Some(status_url), Some(response_url), Some(cancel_url)) => Ok(Ticket {
                    status_url,
                    response_url,
                    cancel_url,
                }),
                _ => Err(NotSent {
                    message: "fal.ai took the request but did not say where to follow it, so it may have been charged.".to_owned(),
                    maybe_charged: true,
                }),
            }
        }
        500..=599 => Err(NotSent {
            message: format!("{} It may have been charged.", a.says(key)),
            maybe_charged: true,
        }),
        _ => Err(NotSent {
            message: a.says(key),
            maybe_charged: false,
        }),
    }
}

fn settled(a: &Answer, key: &str) -> Result<(), Trouble> {
    match a.status {
        200..=299 => Ok(()),
        408 | 429 | 500..=599 => Err(Trouble::Passing(a.says(key))),
        _ => Err(Trouble::Refused(a.status, a.says(key))),
    }
}

pub fn status(key: &str, t: &Ticket) -> Result<Status, Trouble> {
    let a = get(&t.status_url, key)?;
    settled(&a, key)?;
    let v = a.json();
    match v["status"].as_str() {
        Some("IN_QUEUE") => Ok(Status::Queued),
        Some("IN_PROGRESS") => Ok(Status::Making),
        Some("COMPLETED") => Ok(match v["error"].as_str().filter(|e| !e.is_empty()) {
            Some(e) => Status::Failed(format!("fal.ai: {}", net::plain(e, key))),
            None => Status::Completed,
        }),
        _ => Err(Trouble::Passing(
            "fal.ai answered in a way Helm does not know.".to_owned(),
        )),
    }
}

/// Where the finished file is.
pub fn result(bases: &Bases, key: &str, t: &Ticket) -> Result<String, Trouble> {
    let a = get(&t.response_url, key)?;
    settled(&a, key)?;
    let v = a.json();
    let url = v["video"]["url"]
        .as_str()
        .or_else(|| v["images"][0]["url"].as_str())
        .or_else(|| v["image"]["url"].as_str())
        .ok_or_else(|| Trouble::Refused(200, "fal.ai finished but gave no file.".to_owned()))?;
    if !bases.is_result(url) {
        return Err(Trouble::Refused(
            200,
            "fal.ai finished, but its file is at an address Helm does not trust.".to_owned(),
        ));
    }
    Ok(url.to_owned())
}

pub fn cancel(key: &str, t: &Ticket) -> Cancelled {
    let asked = net::agent(CALL)
        .put(&t.cancel_url)
        .header("Authorization", &bearer(key))
        .send_empty()
        .and_then(read);
    match asked {
        Ok(a) if (200..300).contains(&a.status) => Cancelled::Yes,
        Ok(a) if a.body.contains("ALREADY_COMPLETED") => Cancelled::TooLate,
        _ => Cancelled::Unknown,
    }
}

/// Fetch a finished file into `to` (which must not exist). Answers its type as fal gave it.
pub fn download(bases: &Bases, url: &str, to: &Path) -> Result<String, String> {
    let lost = || "The finished file could not be fetched from fal.ai.".to_owned();
    if !bases.is_result(url) {
        return Err("The file's address is not one Helm trusts.".to_owned());
    }
    // No key: a finished file's address is enough to fetch it.
    let mut res = net::agent(TRANSFER).get(url).call().map_err(|_| lost())?;
    if res.status().as_u16() != 200 {
        return Err(format!(
            "The finished file could not be fetched from fal.ai ({}).",
            res.status().as_u16()
        ));
    }
    let kind = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let unsaved = |e: std::io::Error| format!("The finished file could not be saved: {e}");
    let mut out = File::options()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(unsaved)?;
    let mut from = res.body_mut().with_config().limit(MAX_FILE).reader();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = from.read(&mut buf).map_err(|_| lost())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(unsaved)?;
    }
    out.sync_all().map_err(unsaved)?;
    Ok(kind)
}
