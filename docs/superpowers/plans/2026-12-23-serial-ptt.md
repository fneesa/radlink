# Serial PTT Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans, inline (the owner's choice for this project). Steps are RED, GREEN, commit.

**Goal:** The gateway keys a radio through RTS or DTR of a USB serial adapter and plays the voice of the group to it.

**Architecture:** `radlink-ptt::serial` implements `PttLine`; `radlink-audio` gets playback from a source, shared per card; `radlink-gateway::voice` feeds it while the group keys the radio.

**Tech Stack:** Rust, `serial2` 0.2 (BSD-2-Clause OR Apache-2.0), CPAL.

**Spec:** `docs/superpowers/specs/2026-12-23-serial-ptt-design.md`

## Global Constraints

- Repository in English. Nothing about the FC10 PRO that was not measured.
- No path may key a radio without `Fleet::request_tx` and a stored audit record.
- Every wait under the core lock is bounded (0.5 s).
- `cargo clippy -D warnings`, `cargo deny`, all tests with LiveKit and PostgreSQL.

## Review Focus

1. The adapter hangs while a request to key is under way: the line must not stay on afterwards (Task 1).
2. The adapter is unplugged while transmitting, and comes back: released, and not keyed again (Tasks 1, 3).
3. A second person speaks while the rest of the first is still being played (Task 5).
4. The sound output stops during a transmission (Task 5).
5. A radio with a simulated PTT must not get sound: its VOX could transmit (Task 5).

## Tasks

### Task 1: `radlink-ptt::serial`

**Produces:** `enum Pin { Rts, Dtr }`; `SerialPtt::new(port: &str, pin: Pin) -> SerialPtt` (never fails; opens on first use); `fn ports() -> Vec<(String, String)>` (stable name, device); `PttLine::problem(&self) -> Option<String>` with default `None`; `Fleet::check(&mut self, now)` writes the wanted state again to every radio in `Idle` or `Tx` and calls `on_disconnect` on an error.

- [ ] Tests with a fake port that records `(Pin, bool)`: after opening the PTT line is lowered before the other; `set(true)` changes only the PTT line; a failed call closes the port, and the next one opens it again; a port that cannot be opened is `Disconnected` with a `problem`; a call that hangs returns within 0.6 s, and after a late `true` the line ends `false`; dropping lowers the line.
- [ ] Tests of `check`: an idle radio whose line fails becomes `Disconnected`; a transmitting one is released and locks the others until its line confirms.

### Task 2: Configuration

**Produces:** `PttMethod::Serial { port: String, line: SerialLine, lead_ms: u32 }`, `SerialLine { Rts, Dtr }`, `PttMethod::is_physical()`.

- [ ] Tests: `line` is required; `/dev/ttyUSB0`, empty and relative names are refused, `COM3` and `/dev/serial/by-id/x` accepted; the same port twice is refused; `lead_ms` 0..=1000; a proposal that changes the PTT of a radio, or adds a radio with a physical PTT, is refused.

### Task 3: The gateway uses the line

- [ ] `ptt_line` returns `SerialPtt`; GPIO is still refused; `controlled_bridge` is still refused, with the true reason.
- [ ] `Core::tick` calls `Fleet::check` once a second, and brings a `Disconnected` radio back when its line and its sound cards are there. Test: adapter gone and back while idle; audio still missing keeps it `Disconnected`.
- [ ] Status per radio: `ptt_physical`, `ptt_problem`. Banner, TX question and start message follow the mode.
- [ ] `--list-serial`, `--test-ptt <radio>`. Test: without the typed word nothing is keyed; with it, keyed once and released, both in the audit log.

### Task 4: Playback from a source

**Produces:** `PlayFn = Box<dyn FnMut(&mut [f32], u32) + Send>` (mono, rate); `StreamSession::play(self, PlayFn) -> Self`; `Hub::tap(channel)` shares an output, too.

- [ ] Tests: the source is written to all channels; two radios get only their own side and one open stream; a mono output cannot be split.

### Task 5: The voice on the radio

**Produces:** `Outlet` in `voice/sound.rs`: `push`, `start`, `clear`, `left`, `alive`, `player`; `In::Released` in `member.rs`; `Line::player() -> Option<PlayFn>`.

- [ ] Tests of `Outlet`: lead first, then the sound unchanged; a gap is refilled with a short lead; bounded; another rate.
- [ ] End to end with LiveKit: the radio is keyed, hears the tone of the phone after the lead, and is released only after the rest; the five points of the review focus.

### Task 6: Packages, documents, proof

- [ ] systemd unit and installer: access to `ttyUSB` and `ttyACM`, also for an adapter plugged in later.
- [ ] VM with an emulated FTDI adapter: trace of the lines at start, keying, `kill -9`, unplugging.
- [ ] `docs/gateway/PTT.md` and every place that says "simulated". All checks, self-review, pull request.
