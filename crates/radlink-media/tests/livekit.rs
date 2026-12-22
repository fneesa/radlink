//! Against a real LiveKit with the keys of the tests; see the workflow.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use radlink_media::{Event, Room, FRAME};
use serde_json::{json, Value};
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

const KEY: &str = "devkey";
const SECRET: &str = "test-secret-test-secret-test-secret-0";

fn livekit() -> Option<String> {
    let url = std::env::var("RADLINK_TEST_LIVEKIT").ok();
    if url.is_none() {
        eprintln!("skipped: RADLINK_TEST_LIVEKIT is not set");
    }
    url
}

fn token(who: &str, room: &str, secret: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let grant = json!({ "roomJoin": true, "roomList": true, "roomAdmin": true, "room": room });
    let claims = json!({ "iss": KEY, "sub": who, "nbf": now - 5, "exp": now + 600, "video": grant });
    let b = |v: &str| URL_SAFE_NO_PAD.encode(v);
    let text = format!("{}.{}", b(r#"{"alg":"HS256","typ":"JWT"}"#), b(&claims.to_string()));
    let sign = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes()), text.as_bytes());
    format!("{text}.{}", URL_SAFE_NO_PAD.encode(sign))
}

async fn ready(events: &mut Receiver<Event>) {
    match timeout(Duration::from_secs(10), events.recv()).await {
        Ok(Some(Event::Ready)) => {}
        Ok(Some(Event::Ended(why))) => panic!("ended: {why}"),
        _ => panic!("not ready"),
    }
}

async fn ended(events: &mut Receiver<Event>) -> String {
    match timeout(Duration::from_secs(20), events.recv()).await {
        Ok(Some(Event::Ended(why))) => {
            assert!(events.recv().await.is_none(), "nothing comes after the end");
            why
        }
        _ => panic!("no end"),
    }
}

/// Speaks for a second, and returns the loudest sample per device that `events` brings meanwhile.
async fn tone(room: &Room, events: &mut Receiver<Event>, frames: usize) -> Vec<(String, i16)> {
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    let mut out = vec![];
    for n in 0..frames {
        tick.tick().await;
        let wave = |i: usize| ((n * FRAME + i) as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 10_000.0;
        room.send((0..FRAME).map(|i| wave(i) as i16).collect());
        while let Ok(Event::Voice { device, pcm }) = events.try_recv() {
            out.push((device, pcm.iter().map(|s| s.saturating_abs()).max().unwrap_or(0)));
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn two_rooms_hear_each_other() {
    let Some(url) = livekit() else { return };
    let (a, mut ea) = Room::join(&url, &token("a", "hear", SECRET), true);
    ready(&mut ea).await;
    let (b, mut eb) = Room::join(&url, &token("b", "hear", SECRET), true);
    ready(&mut eb).await;

    let before = tone(&a, &mut eb, 25).await;
    assert!(before.iter().all(|(_, peak)| *peak < 500), "muted at the start: {before:?}");
    for name in ["a", "b", "a"] {
        let (from, to) = if name == "a" { (&a, &mut eb) } else { (&b, &mut ea) };
        from.speak(true);
        let heard = tone(from, to, 50).await;
        assert!(heard.iter().all(|(d, _)| d == name), "{heard:?}");
        assert!(heard.iter().filter(|(_, peak)| *peak > 5_000).count() > 30, "{name}: {heard:?}");
        from.speak(false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        while to.try_recv().is_ok() {}
        let after = tone(from, to, 25).await;
        assert!(after.iter().all(|(_, peak)| *peak < 500), "muted again: {after:?}");
    }
}

/// The server uses the place of somebody who left for the next one. A phone that lost its network
/// comes back while the server still has its old connection.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_later_is_heard_too() {
    let Some(url) = livekit() else { return };
    let (_b, mut eb) = Room::join(&url, &token("b", "back", SECRET), false);
    ready(&mut eb).await;
    let mut last = None;
    let mut heard = vec![];
    for (n, who) in ["a", "a", "c", "a", "a", "c", "c", "a"].into_iter().enumerate() {
        // Sometimes the last one has left properly.
        if n % 3 == 2 {
            drop(last.take());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let (a, mut ea) = Room::join(&url, &token(who, "back", SECRET), true);
        ready(&mut ea).await;
        a.speak(true);
        // The connection for the new voice takes a moment, longer on a busy computer.
        let loud = |all: Vec<(String, i16)>| all.iter().filter(|(d, peak)| d == who && *peak > 5_000).count();
        let mut wait = 0;
        while loud(tone(&a, &mut eb, 5).await) == 0 && wait < 40 {
            wait += 1;
        }
        heard.push((wait * 100, loud(tone(&a, &mut eb, 40).await)));
        a.speak(false);
        last = Some((a, ea));
    }
    eprintln!("ms until the voice came, packets of 40 after that: {heard:?}");
    assert!(heard.iter().all(|(_, n)| *n > 30), "{heard:?}");
}

/// Many sound cards deliver more than 20 ms at once.
#[tokio::test(flavor = "multi_thread")]
async fn sound_in_large_blocks_arrives_whole() {
    let Some(url) = livekit() else { return };
    let (a, mut ea) = Room::join(&url, &token("a", "blocks", SECRET), true);
    ready(&mut ea).await;
    let (_b, mut eb) = Room::join(&url, &token("b", "blocks", SECRET), false);
    ready(&mut eb).await;
    a.speak(true);
    let mut heard = 0;
    for n in 0..11 {
        // The first block can get lost while the track is being unmuted.
        for _ in 0..10 {
            a.send(vec![1_000; FRAME]);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(Event::Voice { pcm, .. }) = eb.try_recv() {
            heard += if n > 0 { pcm.len() } else { 0 };
        }
    }
    assert!((95..=105).contains(&(heard / FRAME)), "{} of 100 packets", heard / FRAME);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listener_is_ready_without_a_track() {
    let Some(url) = livekit() else { return };
    let (_a, mut ea) = Room::join(&url, &token("a", "listen", SECRET), false);
    ready(&mut ea).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_token_ends() {
    let Some(url) = livekit() else { return };
    let (_a, mut ea) = Room::join(&url, &token("a", "wrong", "another-secret-another-secret-0000"), true);
    let why = ended(&mut ea).await;
    assert!(why.contains("401"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_ends() {
    let (_a, mut ea) = Room::join("ws://127.0.0.1:9", "t", true);
    ended(&mut ea).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_says_nothing_ends() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (_a, mut ea) = Room::join(&url, "t", true);
    let t = Instant::now();
    ended(&mut ea).await;
    assert!(t.elapsed() < Duration::from_secs(17));
}

fn participants(url: &str, room: &str) -> usize {
    let auth = format!("Bearer {}", token("admin", room, SECRET));
    let url = format!("{url}/twirp/livekit.RoomService/ListParticipants");
    let r = ureq::post(url).header("Authorization", auth).header("Content-Type", "application/json");
    let text = r.send(json!({ "room": room }).to_string()).unwrap().body_mut().read_to_string().unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["participants"].as_array().map_or(0, Vec::len)
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_is_seen_by_the_server() {
    let Some(url) = livekit() else { return };
    let (a, mut ea) = Room::join(&url, &token("a", "leave", SECRET), true);
    ready(&mut ea).await;
    let count = |url: String| tokio::task::spawn_blocking(move || participants(&url, "leave"));
    assert_eq!(count(url.clone()).await.unwrap(), 1);
    drop(a);
    let t = Instant::now();
    while count(url.clone()).await.unwrap() > 0 {
        assert!(t.elapsed() < Duration::from_secs(3), "still there");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
