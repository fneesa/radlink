# RADLINK Client, part 1: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Android PoC handhelds and phones talk to each other in groups, one speaker at a time, also with the screen off.

**Architecture:** `radlink-voice` (Rust, Axum) owns devices, groups and the floor and talks to apps over one WebSocket each. LiveKit carries the voice; one group is one room. The app (Kotlin) keeps both connections in a foreground service.

**Tech stack:** Rust workspace as it is, plus `ureq` and `ring` (both already in the tree) and `qrcode`. LiveKit server 1.14. Kotlin, Android Views, LiveKit Android SDK 2.32, OkHttp.

**Spec:** `docs/superpowers/specs/2026-12-22-radlink-client-design.md`

## Global constraints

- English everywhere: code, UI, docs, commits (G-05). Apache-2.0-compatible licences only; `deny.toml` stays as it is.
- Floor limit 60 s (allowed 10–300). Lease 3 s, renewed every 1 s. No queue, no priority.
- Join code: 8 characters, once, 15 minutes. Five wrong codes from an address: blocked for 15 minutes.
- LiveKit access: 10 minutes. Control protocol version 1.
- Android 5.0 (API 21) and later; usable at 240 × 320 and with arrow keys. Package `io.github.fneesa.radlink`.
- The microphone is captured only while the device holds the floor. Receivers play only the holder.
- No voice is recorded. Names of groups and devices are never sent anywhere but this server and LiveKit.
- Existing gateway behaviour and tests do not change.

## Review focus

1. **The button is pressed and released before the server answers.** The late `granted` must not open the microphone. (Task 5)
2. **The same device connects twice** (network change before the old connection is noticed). The new connection wins; the old one ending must not end the new one's floor or membership. (Task 3)
3. **A group or device is deleted while someone in it speaks.** The floor ends, everyone is told, nothing is left behind. (Task 3)
4. **A phone clock that is wrong** by minutes. Nothing in the app may compare its clock with the server's; durations are sent, not times. (Tasks 3, 5)
5. **A state file that is damaged or cannot be written.** The server refuses to start with a clear message, or refuses the change and keeps the old state. It never starts empty. (Task 2)

## Files

| Path | Responsibility |
|---|---|
| `crates/radlink-service/src/{auth,audit_sink,testing}.rs` | Moved from the gateway, shared by both servers |
| `crates/radlink-floor/src/lib.rs` | Floor rules, no I/O |
| `crates/radlink-voice/src/config.rs` | `voice.toml` |
| `crates/radlink-voice/src/registry.rs` | Devices, groups, join codes, state file |
| `crates/radlink-voice/src/livekit.rs` | Access tokens and the few LiveKit calls |
| `crates/radlink-voice/src/hub.rs` | Who is connected and what each message causes, no I/O |
| `crates/radlink-voice/src/server.rs`, `main.rs`, `static/` | HTTP, WebSocket, admin page, start-up |
| `apps/android/app/src/main/java/io/github/fneesa/radlink/` | `Talk.kt` (state, pure), `Protocol.kt` (pure), `Control.kt`, `Voice.kt`, `Tones.kt`, `Ptt.kt`, `RadioService.kt`, activities |
| `packaging/voice/` | Compose file, Caddy file, example configuration |

---

### Task 1: Shared crate and floor rules

**Files:** create `crates/radlink-service`, `crates/radlink-floor`; modify `Cargo.toml`, `crates/radlink-gateway/{Cargo.toml,src/main.rs}`.

**Produces:**
- `radlink_service::{auth, audit_sink}` with today's items; `radlink_service::testing::{tmp, TempDir, MemSink, write_file}` behind feature `testing`. `Action` gains `ManageVoice` (admin).
- `radlink_floor::Floors::new(limit: Duration, lease: Duration)`
- `request(&mut self, group: &str, device: &str, press: u64, now: Instant) -> Result<(), Denied>`; `Denied::{Busy, PressAgain}`
- `renew(&mut self, device, press, now) -> bool`, `release(&mut self, device, press) -> Option<Ended>`, `end_device(&mut self, device, why: Why) -> Option<Ended>`, `end_group(&mut self, group, why) -> Option<Ended>`, `tick(&mut self, now) -> Vec<Ended>`, `holder(&self, group) -> Option<&Holder>`
- `Holder { device: String, press: u64, since: Instant }`, `Ended { group, device, press, why: Why, lasted: Duration }`, `Why::{Released, TimeLimit, Lost, Left, Removed, Admin}`

- [ ] Move the two modules; run `cargo test -p radlink-gateway -p radlink-service`: the same tests pass as before the move.
- [ ] Write the floor tests: `the_first_request_wins`, `a_second_press_of_the_holder_is_not_a_second_floor`, `the_floor_ends_at_the_limit_and_the_same_press_cannot_go_on`, `three_seconds_without_renewal_free_the_floor`, `an_old_release_does_not_end_a_new_press`, `a_device_holds_one_floor_at_most`, `groups_do_not_influence_each_other`. They fail to compile.
- [ ] Implement; `cargo test -p radlink-floor` passes. Commit.

### Task 2: Configuration, registry and join codes

**Files:** create `crates/radlink-voice/{Cargo.toml,src/config.rs,src/registry.rs}`, `configs/voice.example.toml`.

**Produces:**
- `VoiceConfig { name, public_url, state_file, tokens_file, audit_file, floor_limit_secs, network, livekit: { api_url, public_url, keys_file } }`, `config::parse(&str) -> Result<VoiceConfig, String>`
- `Registry::open(path) -> Result<Registry, String>`; every change is written before it is visible: `add_device(name, groups) -> Result<Id, String>`, `remove_device(id)`, `add_group(name)`, `remove_group(id)`, `set_member(group, device, Option<Member { may_speak: bool }>)`, `new_code(device, now) -> String`, `join(code, address, now) -> Result<(Id, String /* token */), JoinError>`, `identify(token) -> Option<Id>`; `JoinError::{Wrong, Blocked}`. Codes are kept in memory only.

- [ ] Tests: `a_code_works_once_and_for_fifteen_minutes`, `five_wrong_codes_block_only_that_address`, `the_file_holds_no_token_or_code`, `a_new_code_does_not_end_the_old_token_until_it_is_used`, `a_damaged_file_is_an_error_and_not_an_empty_start`, `a_change_that_cannot_be_written_is_not_made`, `names_are_checked` (1–40 characters, no control characters, unique), `the_example_configuration_is_valid`.
- [ ] Implement; tests pass. Commit.

### Task 3: Hub

**Files:** create `crates/radlink-voice/src/hub.rs`.

**Consumes:** `Floors`, `Registry`.
**Produces:**
- `FromApp::{Select{group}, FloorRequest{id}, FloorRenew{id}, FloorRelease{id}}`, `ToApp::{Welcome, Access, Granted, Denied, Floor, Revoked, Members, Removed}`: serde, `{"type":"floor_request","id":7}`. `Floor` carries `holder: Option<{device, name}>`.
- `Hub::connect(&mut self, device, now) -> (Conn, Vec<Out>)`, `message(&mut self, Conn, FromApp, now) -> Vec<Out>`, `disconnect(&mut self, Conn, now) -> Vec<Out>`, `tick`, `device_removed`, `group_removed`, `membership_changed`, `release_group`, `set_voice_ok(bool)`
- `Out::{Send(Conn, ToApp), Close(Conn), Access{conn, group, may_speak}, Leave{device, group}, Audit{kind, device, text}}`: effects are carried out by the server.
- Denied reasons on the wire: `busy`, `listen_only`, `press_again`, `no_group`, `no_voice`.

- [ ] Tests: `two_devices_in_a_group_hear_about_each_other`, `another_group_hears_nothing`, `a_listener_cannot_get_the_floor`, `changing_the_group_ends_the_transmission`, `a_new_connection_replaces_the_old_one_and_the_old_ones_end_changes_nothing`, `removing_a_speaking_device_frees_the_group`, `removing_a_group_tells_its_members`, `without_livekit_nobody_gets_the_floor`, `each_transmission_is_recorded_once_with_its_end`, `messages_contain_durations_and_no_clock_times`, `an_unknown_message_is_ignored`.
- [ ] Implement; tests pass. Commit.

### Task 4: LiveKit, server and admin page

**Files:** create `src/{livekit,server,main}.rs`, `static/{admin.html,admin.js}`; modify `.github/workflows/windows-build.yml` (LiveKit service in `linux-test`).

**Produces:**
- `livekit::access(keys, device, name, group, may_speak, now_unix) -> String` (JWT HS256: `roomJoin`, `room`, `canPublish`, `canPublishSources:["microphone"]`, `canSubscribe`, no data)
- `LiveKit::{participants(room), remove(room, device), mute(room, device, track)}`
- HTTP: `POST /v1/join {code}` → `{token, device, server}`; `GET /v1/connect?v=1` (WebSocket, bearer token); `/api/state`, `/api/devices`, `/api/devices/{id}`, `/api/devices/{id}/code`, `/api/groups`, `/api/groups/{id}`, `/api/groups/{id}/members/{device}`, `/api/groups/{id}/release`, `/api/events`; `/healthz`, `/readyz`; `/` admin page.
- Join link in the QR code: `radlink://join?server=<public_url>&code=<code>`.
- Every 5 s the server compares room members with the hub: strangers are removed, and someone who sends without the floor in two checks in a row is muted and recorded.

- [ ] Unit test of the token against a fixed key and time. Router tests as in the gateway: every `/api` path needs a token, changes need an administrator, wrong codes are limited by the address the proxy reports and only if there is a proxy.
- [ ] Integration tests over real sockets, with LiveKit from `RADLINK_TEST_LIVEKIT` (skipped with a message if unset): `a_device_joins_and_talks`, `a_removed_device_is_out_and_its_old_access_is_refused`, `a_stranger_is_removed_from_the_room`, `silence_on_the_line_frees_the_floor`.
- [ ] Implement; try the page in a browser: add a group, a device, show the code, remove it. Commit.

### Task 5: App, without voice

**Files:** create `apps/android` (Gradle wrapper with checksum, `app` module), `Talk.kt`, `Protocol.kt`, `Control.kt`, JVM tests.

**Produces:**
- `Protocol.parse(text): Incoming?`, `Protocol.select/request/renew/release(...)`: String
- `class Talk(send: (String) -> Unit, act: (Act) -> Unit)` with `connected()`, `lost()`, `incoming(Incoming)`, `press()`, `letGo()`, `everySecond()`, `state: State`; `State::{Offline, Connecting, Idle, Asking, Speaking, Listening(name)}`; `Act::{OpenMicrophone, CloseMicrophone, Play(tone), JoinRoom(url, token), LeaveRoom, Hear(device?), Removed}`

- [ ] JVM tests: `the_microphone_opens_only_after_the_grant`, `a_grant_after_letting_go_is_given_back_and_opens_nothing`, `losing_the_connection_closes_the_microphone_at_once_and_warns`, `pressing_without_a_connection_warns`, `only_the_holder_is_heard`, `a_revoked_floor_needs_a_new_press`, `renewal_is_sent_every_second_while_speaking`, `an_unknown_message_changes_nothing`, `a_time_in_a_message_is_never_compared_with_the_phone_clock`.
- [ ] Implement; `./gradlew test` passes. Commit.

### Task 6: App, voice, buttons and screens

**Files:** create `Voice.kt`, `Tones.kt`, `Ptt.kt`, `RadioService.kt`, `JoinActivity.kt`, `TalkActivity.kt`, `ButtonActivity.kt`, `SettingsActivity.kt`, `BootReceiver.kt`, resources, manifest; modify the workflow (job `android`: unit tests, lint, APK, emulator test).

**Consumes:** `Talk`, `Act`.
**Produces:** `Ptt` sources: screen button, key code while open, broadcast pairs, headset button (press on, press off), accessibility service (off by default). `PttChoice` is stored and tested on the button screen.

- [ ] Instrumented tests: `join_with_a_code`, `hold_to_talk_opens_and_closes_the_microphone` (checked with the system's list of active recordings), `a_broadcast_button_works_with_the_screen_off`, `everything_is_reachable_with_arrow_keys`.
- [ ] Implement. Run on Android 9 and 15 emulators at 240 × 320 and phone size, against `radlink-voice` and LiveKit on this machine; look at every screen.
- [ ] Two participants: a tone sent by a second member with the floor arrives in the app; without the floor it is not played.
- [ ] Commit.

### Task 7: Packaging, documentation, release

**Files:** create `packaging/voice/{compose.yaml,Caddyfile,livekit.yaml,radlink-voice.Dockerfile,.env.example}`, `docs/voice/{INSTALL,DEVICES,PRIVACY}.md`; modify `README.md`, `docs/README.md`, `docs/gateway/{DECISIONS,SECURITY}.md`, `.github/workflows/windows-build.yml`, `packaging/android/new-app-key.sh`.

- [ ] The Linux package and the voice package are built in CI. The APK is signed in the `release` job if the key exists; without it the release goes out without an APK and says so.
- [ ] Start the compose set on this machine with a local certificate; the app's debug build joins and talks through it.
- [ ] `DEVICES.md`: test checklist and an empty table of tested models. No model is listed without a test.
- [ ] All checks, then one pull request to `main`. The owner merges it, because a merge is a release.
