//! The PC that hosts the speech server tells the hub whether it answers, about once a minute.
//!
//! The hub probes the speech server's health address from its own machine; when the path between
//! the two stalls for a minute or two, those probes fail even though the server is fine, and an
//! outage would be declared for nothing. The machine the server runs on can answer that question
//! directly on loopback, so it says so: a `speech_beat` frame up the same relay line, with a
//! plain sentence when down. A beat is only ever sent by a PC whose own loopback check has
//! answered healthy at least once since this process started — a PC with nothing on that port
//! never beats, and never says down either.

use crate::client::{Client, LineState};
use crate::sink::{local_health, LocalHealth, LOCAL_PROBE};
use std::sync::Arc;
use std::time::Duration;

/// How often the PC looks at its own speech server and tells the hub what it saw.
pub(crate) const BEAT_EVERY: Duration = Duration::from_secs(60);
/// How long to wait before a failed look is confirmed by a second one. One failure is likely a
/// hiccup; only a second, a few seconds later, says the server is really not answering.
pub(crate) const CONFIRM_AFTER: Duration = Duration::from_secs(10);

/// What one PC knows about hosting the speech server: whether its own check has ever answered
/// healthy since it started. Until it has, nothing it sees counts — a machine that does not run
/// the server must never beat for one.
#[derive(Default)]
pub(crate) struct Beat {
    hosts: bool,
}

impl Beat {
    /// The frame to send up for one look at the server, or `None` when this PC has no business
    /// reporting it yet. A down sentence is plain words only; an HTTP status is named as a
    /// number, never the raw error text.
    pub(crate) fn frame(&mut self, look: &LocalHealth) -> Option<(bool, Option<String>)> {
        match look {
            LocalHealth::Healthy => {
                self.hosts = true;
                Some((true, None))
            }
            LocalHealth::Down(why) => {
                if !self.hosts {
                    return None;
                }
                let mut plain =
                    "the speech server on this PC does not answer its health check".to_owned();
                if let Some(code) = why.strip_prefix("status ") {
                    plain.push_str(&format!(" (HTTP {code})"));
                }
                Some((false, Some(plain)))
            }
        }
    }
}

/// Look at this machine's own speech server, confirming a failure with a second look after
/// `confirm`. The second answer is the one that counts.
pub(crate) async fn look_twice(port: u16, confirm: Duration) -> LocalHealth {
    let first = tokio::task::spawn_blocking(move || local_health(port, LOCAL_PROBE))
        .await
        .unwrap_or_else(|_| LocalHealth::Down("the check did not finish".into()));
    if matches!(first, LocalHealth::Healthy) {
        return first;
    }
    tokio::time::sleep(confirm).await;
    tokio::task::spawn_blocking(move || local_health(port, LOCAL_PROBE))
        .await
        .unwrap_or_else(|_| LocalHealth::Down("the check did not finish".into()))
}

/// The beat loop: once a minute, if the hub has named a speech port and the line is up, look at
/// the server here and send what the looks say. A dropped send is fine: the next minute sends
/// again. Nothing happens until the hub's welcome names a port to check.
pub async fn run(client: Arc<Client>) {
    let mut beat = Beat::default();
    loop {
        tokio::time::sleep(BEAT_EVERY).await;
        let handle = client.handle();
        if handle.state() != LineState::Online {
            continue;
        }
        let Some(port) = client.speech_port() else {
            continue;
        };
        let look = look_twice(port, CONFIRM_AFTER).await;
        if let Some((up, detail)) = beat.frame(&look) {
            handle.speech_beat(up, detail.as_deref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pc_beats_only_for_a_server_it_has_seen_and_says_down_at_once() {
        let plain = "the speech server on this PC does not answer its health check";
        let refused = || LocalHealth::Down("connection refused".to_owned());
        let up = || Some((true, None));
        // Each row: a sequence of looks at the server, and the frames they produce.
        type Frames = Vec<Option<(bool, Option<String>)>>;
        let cases: Vec<(Vec<LocalHealth>, Frames)> = vec![
            // Nothing has answered healthy yet: a PC with no server there says nothing.
            (vec![refused()], vec![None]),
            // Once seen, this PC is the authority: an up beat, then down at once, then up again.
            (
                vec![LocalHealth::Healthy, refused(), LocalHealth::Healthy],
                vec![up(), Some((false, Some(plain.to_owned()))), up()],
            ),
            // An HTTP error of its own is named as a status number, never the raw text.
            (
                vec![
                    refused(),
                    LocalHealth::Healthy,
                    LocalHealth::Down("status 503".to_owned()),
                ],
                vec![
                    None,
                    up(),
                    Some((false, Some(format!("{plain} (HTTP 503)")))),
                ],
            ),
        ];
        for (looks, want) in cases {
            let mut beat = Beat::default();
            let got: Vec<_> = looks.iter().map(|l| beat.frame(l)).collect();
            assert_eq!(got, want);
        }
    }

    #[tokio::test]
    async fn a_look_is_confirmed_before_it_says_down() {
        // A server that answers: the first look is enough.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            // Every look gets an answer, and each request is read before the reply: closing a
            // socket with an unread request makes Windows reset it, which reads as down.
            for mut stream in listener.incoming().flatten() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 1024];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        assert_eq!(
            look_twice(port, Duration::from_millis(10)).await,
            LocalHealth::Healthy
        );

        // A port with nothing listening: the first look fails, and so does the second after the
        // short confirm — that is a down.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = free.local_addr().unwrap().port();
        drop(free);
        assert!(matches!(
            look_twice(free_port, Duration::from_millis(10)).await,
            LocalHealth::Down(_)
        ));
    }
}
