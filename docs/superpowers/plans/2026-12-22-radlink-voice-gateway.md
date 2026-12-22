# Radios in PoC groups Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A radio on a RADLINK gateway is a member of a PoC group: what it receives is heard in the group, and what the group says keys the radio (simulated until a PTT adapter is verified).

**Architecture:** A new crate `radlink-media` joins a LiveKit room with str0m and libopus. The gateway gets a module `voice`: a control connection to `radlink-voice`, a pure state machine per radio, and a task that connects both with the sound card and with the gateway's core. The core decides about every transmission, as for a local request.

**Tech Stack:** Rust, str0m 0.26 (`rust-crypto`), livekit-protocol 0.13, opus 0.4 (libopus, cmake), tokio-tungstenite 0.29 (rustls with ring).

**Spec:** `docs/superpowers/specs/2026-12-22-radlink-client-design.md`, sections "What parts 2 and 3 will rely on" and "Part 2: the engine"

## Global Constraints

- English only in the repository. No secrets in `gateway.toml`: device tokens are files.
- Transmitting for a group is **off by default**. Only `[voice]` in the local `gateway.toml` switches it on, and a central proposal cannot change `[voice]`.
- Voice from a group passes the checks of a local TX request: interlock, TX limit, audit, audio present, watchdog.
- PTT is released when the floor ends, when the room or the control connection is lost, and when the holder's sound stops for **500 ms**.
- A device renews the floor every second and gives up after 3 s without an answer. At most 20 messages per second.
- The device must be a member of **exactly one** group. Otherwise it stays out and says why.
- `http://` only for loopback and private IPv4 literals, as in the app; otherwise `https://`.
- A gateway without `[voice]` behaves exactly as before.
- Works on Windows (`+crt-static`) and on glibc 2.36.

## Review Focus

1. The radio hears its own transmission: received sound during a transmission and shortly after it must not ask for the floor (Task 3).
2. The radio user keeps talking after the time limit or a refusal: nothing more is forwarded until the channel was quiet (Task 3).
3. The network goes away while the radio transmits for the group: PTT off at once (Tasks 3 and 6).
4. An emergency release or the TX limit ends a transmission: it does not start again for the same speaker (Tasks 3 and 6).
5. A noisy or permanently open channel must not hold the floor for ever: the server's limit ends it, then point 2 applies (Task 3).

---

### Task 1: `radlink-media`, a LiveKit room for sound

**Files:** Create `crates/radlink-media/{Cargo.toml,src/lib.rs,src/peer.rs,src/sdp.rs}`; modify `Cargo.toml`, `deny.toml` if a licence is missing, `.github/workflows/windows-build.yml` (cmake for `lint` and `linux-test`).

**Interfaces, produces:**

```rust
pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960; // 20 ms, mono
pub enum Event {
    /// The own sound can pass (or, without `speak`, sound can arrive).
    Ready,
    /// Decoded sound of a participant; lost packets are concealed.
    Voice { device: String, pcm: Vec<i16> },
    /// Always the last event.
    Ended(String),
}
pub struct Room; // dropping it leaves the room
impl Room {
    /// Needs a Tokio runtime. Ends with `Ended` if nothing stands after 15 s.
    pub fn join(url: &str, token: &str, speak: bool) -> (Room, tokio::sync::mpsc::Receiver<Event>);
    /// Published muted. Unmuted only while the device has the floor.
    pub fn speak(&self, on: bool);
    /// `FRAME` samples. Never waits; dropped if muted or if the connection is too slow.
    pub fn send(&self, pcm: Vec<i16>);
}
```

- [ ] **Step 1: tests.** `sdp.rs`: `the_offer_tells_whose_track_it_is` (an offer with `a=mid:1` and `a=msid:PA_x|TR_y TR_y` gives `{"1": "PA_x"}`; a section without msid gives nothing). `lib.rs`, with `RADLINK_TEST_LIVEKIT` like the tests of `radlink-voice`: `two_rooms_hear_each_other` (A speaks 1 s of 440 Hz with amplitude 10000 → B gets `Voice` from "a" with a peak above 5000; after `speak(false)` no peak above 500 arrives any more), `a_wrong_token_ends`, `an_unreachable_server_ends`, `leaving_is_seen_by_the_server` (drop → LiveKit's `ListParticipants` is empty within 3 s).
- [ ] **Step 2:** run, expect: does not compile.
- [ ] **Step 3: implement.** One task owns the WebSocket, both `str0m::Rtc` and all sockets. Drain `poll_output` after every change. One UDP socket per own address that leads to a candidate of the server. `Ready` when the subscriber connection stands and, with `speak`, the publisher connection too. Any error ends the room.
- [ ] **Step 4:** tests pass with LiveKit; `cargo deny check` passes.
- [ ] **Step 5:** commit.

### Task 2: the voice server as a library for tests

**Files:** Create `crates/radlink-voice/src/lib.rs`; modify `main.rs`, `Cargo.toml` of the gateway (dev-dependency).

**Produces:** `radlink_voice::{config, server::{App, run}}`; the program stays the same.

- [ ] **Step 1:** move the `mod` lines to `lib.rs` as `pub mod`, use them in `main.rs`. All tests of the crate still pass. Commit.

### Task 3: the member, a state machine without I/O

**Files:** Create `crates/radlink-gateway/src/voice/member.rs`.

**Produces:**

```rust
pub enum In { Connected, Lost, Server(FromServer), Room(bool), Radio(bool), Voice, KeyRefused, Unkeyed }
pub enum Out { Send(String), Join { url: String, token: String, speak: bool }, Leave, Speak(bool), Key { speaker: String }, Unkey }
pub struct Member; // new(transmit: bool, first_id: u64)
impl Member {
    pub fn handle(&mut self, i: In, now: Instant) -> Vec<Out>;
    pub fn tick(&mut self, now: Instant) -> Vec<Out>;   // several times per second
    pub fn status(&self) -> Status;                     // state, group, speaker, problem
}
```

- [ ] **Step 1: tests**, one for each line, with a simulated clock:
  - welcome with one group selects it; access joins; `Room(true)` → connected
  - welcome with no group or two groups: not selected, `problem` says "must be a member of exactly one group"
  - radio opens → `floor_request`; granted → `Speak(true)`; radio closes → `Speak(false)` and `floor_release`
  - renewed every second; no answer for 3 s → `Speak(false)`, `floor_release`, nothing more until the radio closes
  - denied or revoked → `Speak(false)`; still open → no new request; closes and opens again → new request
  - somebody else speaks, `transmit = true` → `Key`; floor free → `Unkey`
  - `transmit = false` → never `Key`
  - 500 ms without `Voice` → `Unkey`; `Voice` again → `Key`
  - control lost, or room lost, while keyed → `Unkey` at once; while speaking → `Speak(false)` at once
  - `Radio(true)` while keyed and for 300 ms after it → no request
  - the radio receives while somebody speaks in the group → no `Key` until it stops
  - `KeyRefused` or `Unkeyed` (limit, emergency) → no `Key` for the same speaker's transmission; the next one keys again
  - listen-only member: no request
  - room lost → `select` again after 1 s, then every 3 s
- [ ] **Step 2–4:** red, implement, green. **Step 5:** commit.

### Task 4: configuration and joining

**Files:** Modify `crates/radlink-config/src/lib.rs`, `crates/radlink-gateway/src/{main,proposal,setup}.rs`, `configs/gateway.example.toml`.

**Produces:**

```toml
[voice]
server = "https://voice.example.org"
[[voice.radios]]
radio = 1
transmit = false      # true: what the group says is sent on this radio
open_dbfs = -45.0     # sound above this counts as a received signal
hang_ms = 600         # and so long after it (200..=3000)
```

`VoiceConfig { server, radios: Vec<VoiceRadio> }`; `radlink-gateway --join-voice <radio> <code> [--data-dir …|--config …]` writes the token to `voice-<radio>.token` beside the configuration, readable for the owner only.

- [ ] **Step 1: tests:** defaults; unknown radio, a radio twice, `open_dbfs` outside −90..=0, a server with `http://` and a public name are refused, `http://127.0.0.1:8300` and `http://192.168.1.5` are allowed; a proposal that changes `[voice]` is refused with "[voice] can only be changed on the gateway itself"; a wrong code leaves no file.
- [ ] **Step 2–4:** red, implement, green. **Step 5:** commit.

### Task 5: received sound

**Files:** Create `crates/radlink-gateway/src/voice/sound.rs`; modify `crates/radlink-audio/src/stream.rs`.

**Produces:** `StreamSession::listen(self, f: Box<dyn FnMut(&[f32], u32) + Send>) -> Self` (mono, sample rate); `Frames::new() / push(&[f32], rate) -> Vec<Vec<i16>>` (48 kHz, `FRAME` samples); `Gate::new(open_dbfs, hang) / feed(&[i16], now) -> bool`.

- [ ] **Step 1: tests:** 44.1 kHz, 1 kHz tone in → 48 kHz, 1 kHz out (zero crossings ±1 %), as many samples as time passed (±1 frame), any block size; the gate opens after 40 ms above the level, not on one 20 ms click, and closes `hang_ms` after the last sound; a listener gets a stereo card's own side only.
- [ ] **Step 2–4:** red, implement, green. **Step 5:** commit.

### Task 6: the gateway joins

**Files:** Create `crates/radlink-gateway/src/voice/mod.rs`; modify `crates/radlink-gateway/src/main.rs`.

**Consumes:** everything above. **Produces:** one task per `[[voice.radios]]`; `Core::voice_key(radio, speaker, now) -> bool`, `Core::voice_unkey(radio, now)`; `"voice"` per radio in `/api/status`: `{state, group, speaker, transmit, problem}`; `sim_rx` also gives the member a received signal, with a 1 kHz tone at −20 dBFS as its sound.

- [ ] **Step 1: tests** with a real `radlink-voice` and LiveKit (skipped without `RADLINK_TEST_LIVEKIT`), a second member made of `radlink-media` and a WebSocket: `sim_rx` on → the group hears the tone and the holder is "Radio VHF"; the other member speaks, `transmit = true` → `fleet.is_tx`, audit "TX … by voice: Post 3"; it stops → released; the interlock refuses while the other radio transmits; emergency release → stays off for this speaker; the voice server ends → released within 1 s, and the member comes back when it runs again. Without LiveKit: `voice_key` is refused if the audit log cannot be written and if the audio is not ready.
- [ ] **Step 2–4:** red, implement, green. **Step 5:** commit.

### Task 7: dashboard, documents, packages

**Files:** Modify `crates/radlink-gateway/static/{index.html,app.js}`, `docs/voice/INSTALL.md`, `docs/gateway/{OPERATIONS,SECURITY,DECISIONS}.md`, `README.md`, `packaging/linux/install.sh` if tokens need a place, NOTICE (libopus).

- [ ] The dashboard shows group, speaker and problem of each radio. The documents say how to join a radio, what is simulated, that several people share the name of a radio, and that forwarding what is said on a radio channel needs the consent and the permission that the local rules ask for.
- [ ] All checks: `cargo fmt`, `clippy`, the whole test suite with LiveKit and PostgreSQL, `cargo deny`; build in `debian:12`; Windows in CI.
- [ ] Final review, pull request.
