# RADLINK Client and voice server: design

Status: **approved by the owner on 2026-12-22.**

## Intent

People with an analog handheld, a PoC (push-to-talk over cellular) handheld or a phone talk in the same group. RADLINK connects them itself and does not depend on a third-party PoC app.

Decided by the owner: an own app, one app for Android PoC handhelds of any brand **and** for phones, built on LiveKit.

## Scope

The work has three parts, each with its own plan and its own release:

| Part | Result | Needs |
|---|---|---|
| **1. Voice server and Android app** | PoC handhelds and phones talk to each other in groups | A Linux server, Android devices |
| **2. Gateway joins a group** | A gateway with a *simulated* radio hears and speaks in a group | Part 1 |
| **3. Real analog radio** | An analog handheld talks with the app | Part 2, a radio, a sound card and a PTT interface |

This document designs part 1 in full. For parts 2 and 3 it fixes only what part 1 must not make impossible.

### Goals of part 1

- Hold the PTT button, hear the talk-permit tone, speak; everyone else in the group hears it.
- Works with the screen off and in a pocket, with the PTT button of the handheld.
- One person speaks at a time. A lost connection never blocks a group.
- An administrator adds a device in a minute, and can remove a lost one at once.

### Non-goals of part 1

iPhone, one-to-one calls, text, location, SOS, recording and replay, talking over someone by priority, listening to several groups at once, third-party PoC platforms, Google Play, more than one voice server. End-to-end encryption is left out on purpose: a gateway has to hear the audio.

### Anti-goals

- A transmitter that stays on, or that is keyed from outside without a local administrator having allowed it.
- An app that looks connected while it is not. A person must be able to trust the screen and the tones.

## Limits that cannot be designed away

- **PoC handhelds without Android cannot run the app.** They need an official API of their vendor.
- **The PTT button differs by brand.** Some send a key event, some a broadcast with a name of their own, some need a setting on the device or a key from the vendor. "Universal" means: the app learns the button where Android lets it, and there is always a button on the screen. A model counts as supported only after a recorded test.
- **Android 14 and later** do not let an app start using the microphone by itself after a reboot. There the app shows a notification that has to be tapped once.
- Connecting radios to the internet must be allowed by the licence for the frequency.

## Approaches

| Approach | For | Against |
|---|---|---|
| **LiveKit with an own app (chosen by the owner)** | Codec, jitter, loss, encryption and NAT traversal are solved. Apache-2.0. SDKs for Android (5.0 and later) and for Rust on Windows and Linux | The server needs a domain and open ports |
| Mumble with the Mumla app | Quickest trial | Mumla is GPLv3; one speaker at a time has to be added anyway |
| Own transport, Opus over WebSocket | One port | Stalls on lossy mobile networks; against the project rule not to build a media engine |

The app is written in **Kotlin**, not Flutter. The hard parts (PTT button, screen off, audio routing) are Android code in either case, and it is lighter on small handhelds. An iPhone app would need Apple's own PTT framework anyway.

## Architecture

```mermaid
flowchart LR
  A[PoC handheld<br/>app] -->|control: WebSocket, TLS| V[radlink-voice]
  B[phone<br/>app] -->|control| V
  A <-->|voice: WebRTC, encrypted| L[LiveKit]
  B <-->|voice| L
  V -->|rooms, access| L
  G[gateway<br/>part 2] -.->|both, outgoing only| V
```

- **`radlink-voice`** is a new program, Linux only. It owns devices, groups and the floor (who may speak), and issues LiveKit access. It is the only backend; the app has no other.
- **It is separate from `radlink-gateway --central`.** The central overview still cannot key a radio, and voice needs no PostgreSQL.
- **LiveKit** carries only voice. One group is one LiveKit room.
- Control and voice are separate connections. No voice passes through `radlink-voice`.

### New and changed parts of the repository

| Path | Content |
|---|---|
| `crates/radlink-floor` | Floor rules as a pure state machine with the time as an input. No network |
| `crates/radlink-voice` | Server: API, WebSocket, state file, admin page |
| `apps/android` | The app |
| `packaging/voice` | Compose file for LiveKit, Caddy and `radlink-voice`, with an example configuration |
| Audit log and token file code | Moved out of `radlink-gateway` into a shared crate, not copied. The gateway's tests must pass unchanged |

## Devices and groups

- **Device:** name (for example "Post 3" or "Dewi"), its groups, SHA-256 of its token, time last seen. One entry per handheld, not per person.
- **Group:** name, members, and per member *may speak* or *listen only*.
- A device is in several groups but **uses one at a time**, like the channel knob of a radio.
- Stored in one JSON file, replaced atomically, with hashes instead of tokens. A few hundred devices are the target; there is no database.

**Adding a device:** the administrator enters a name and groups and gets a QR code and the same as an 8-character code. It works once and for 15 minutes; five wrong codes from an address block it for 15 minutes. The app exchanges it for its own token, kept in the Android Keystore.

**Removing a device:** the token stops working, its control connection is closed, it is removed from the LiveKit room, and a floor it holds is released. LiveKit is told to refuse access that was issued before, and the server also checks who is in a room and removes a device that does not belong there.

## Floor control

One floor per group. The server decides; the app only asks.

| Situation | Behaviour |
|---|---|
| Button pressed, group free | Granted. The app opens the microphone and plays the permit tone. Speaking before the tone is lost, as on a trunked radio |
| Two at the same time | The first request the server handles wins; the other gets the busy tone. No queue |
| Button released | Released at once |
| Longer than the limit (60 s, 10–300) | Taken away, with a tone. The button must be let go before a new request counts |
| Connection lost | The holder renews every second. **After 3 seconds without that the floor is free** |
| Server restarted | All floors are free; apps connect again by themselves |
| Listen-only member | Refused |

**Receivers play only the voice of the device the server names as the holder.** A manipulated app that sends without the floor is therefore not heard, and in part 2 not transmitted. The server also mutes it in LiveKit and records it.

### Control messages

JSON over `wss://<server>/v1/connect`, authenticated with the device token. The app names its protocol version when it connects (`?v=1`); an unsupported version is refused with a text that asks for an update. An unknown message is ignored.

| App → server | Server → app |
|---|---|
| `select {group}` | `welcome {device, groups}` |
| `floor_request {id}` | `access {group, url, token}` |
| `floor_renew {id}` | `granted {id, limit_secs}` · `denied {id, reason}` |
| | `renewed {id}`: the app closes the microphone if this stays away for 3 s |
| `floor_release {id}` | `floor {group, holder}` · `revoked {id, reason}` |
| | `members {group, online}` · `removed` |

## The app

Minimum Android 5.0 (what the LiveKit SDK supports). Works with a touch screen, and with the arrow keys and OK button of handhelds without one. Must be usable on a 240 × 320 screen.

```
┌──────────────────────┐   ┌──────────────────────┐
│ ● Connected      82% │   │ PTT button           │
│                      │   │                      │
│      OPERATIONS    ▸ │   │ Press the PTT button │
│      6 online        │   │ of your radio now.   │
│                      │   │                      │
│   ▶ Post 3 speaking  │   │ ✓ Found: key 285     │
│                      │   │ Screen off: ✓ works  │
│  ┌────────────────┐  │   │                      │
│  │  HOLD TO TALK  │  │   │ [Again]  [Use this]  │
│  └────────────────┘  │   │ Not found? Enter name│
└──────────────────────┘   └──────────────────────┘
```

- **Screens:** join (scan or type the code), talk, choose group, PTT button, settings (volume, tones, connection details for support).
- **States** are always visible and audible: connected, connecting, no connection (a warning tone, repeated while the button is pressed), someone speaking, you are speaking, busy.
- **PTT sources:** button on the screen; key events while the app is open; known broadcast names, and one that can be typed in; the button of a wired or Bluetooth headset; an accessibility service as an option, for models that need it. The PTT screen also tests with the screen off, and says honestly if that does not work.
- **Runs in the background** as a foreground service of type `microphone` and `mediaPlayback`, with a permanent notification. The microphone is captured **only while the device holds the floor**.
- **Audio:** Opus, mono, with DTX and error correction. Speaker by default, headset if connected. A phone call has priority: the floor is released and voice is paused.
- **Update:** the app says when a newer version exists and opens the release page. It does not install by itself.
- **Language:** English (G-05). All texts are in the Android resource file, so a translation needs no code.
- Package name `io.github.fneesa.radlink`; it can never change once people have installed the app.

## Administration

A page served by `radlink-voice`, in the style of the existing dashboards: devices (online, last seen, group), add and remove, groups and members, who is speaking, recent events, and release of a floor. Named administrator tokens as in the gateway. The administrator can see who speaks but cannot listen on this page.

## Security and privacy

- Everything uses TLS or DTLS-SRTP. The app refuses a server without a valid certificate; a debug build may use a local test server.
- `radlink-voice` listens on localhost only, behind Caddy, following the rule of the gateway.
- Audit log in the existing hash-chained format: device added or removed, group changed, each transmission with device, group, start, end and reason, refused logins. **No voice is recorded.**
- Names and transmission times are personal data. The log is limited in size as in the gateway, and the documentation says what is stored so that the operator can inform the users.
- The LiveKit server could technically hear the voice. It must therefore run on a machine the owner controls.

### Open ports on the server

| Port | For |
|---|---|
| 443/tcp (and 80/tcp for the certificate) | Control, admin page, LiveKit signalling |
| 7882/udp | Voice, on one port |
| 7881/tcp, 3478/udp | Voice when UDP is blocked, and STUN/TURN |

Radio sites and phones need no open port.

## What parts 2 and 3 will rely on

**Required by the owner on 2026-12-22:** whoever builds a RADLINK gateway can talk with the PoC groups through it, with conventional handhelds only and without buying a PoC handheld.

- **Set up once, then automatic.** An administrator makes a join code for the gateway, as for a phone. The gateway uses it once, and each radio is assigned to a group. From then on it connects by itself at every start.
- **The radio is the member of the group**, for example "Radio VHF, post 1". An analog handheld does not say who is speaking, so its users share that name.
- **Gateways anywhere can share a group** if they use the same voice server.
- The question whether a radio may transmit what a group says is asked at the gateway during this setup, because of the rule below.

- A gateway enrols like a device, connects outwards only, and is a member of a group.
- **Transmitting for a group is off by default.** Only `[voice]` in the local `gateway.toml` can switch it on, and a central proposal cannot change that section.
- Voice from a group passes the same checks as a local TX request: interlock, TX limit, audit, audio present. PTT is released when the floor ends, when the holder's audio stops, or when the connection is silent for 500 ms.
- One radio belongs to exactly one group, so two groups never compete for one channel.
- Signals from the radio (COR, CTCSS or voice detection) request the floor like any device. If someone else has it, the radio user is not forwarded; an analog radio cannot be told to stop.
- Lead time, hang time, tail guard and high-pass filter are settings per radio, in part 2.
- The LiveKit library for Rust brings a large C++ part. Part 2 starts by measuring whether it runs in the gateway or in a helper process, so that a crash there can never hold a PTT line.

### Part 2: the engine, measured on 2026-12-22

Two small programs did the same thing against LiveKit 1.14.1: two participants, one sends a tone, the other measures.

| | LiveKit SDK for Rust 0.15.0 | str0m 0.26.0 with libopus |
|---|---|---|
| Delay from the first sample to the decoder's output | 54 to 74 ms, with jitter buffer | 9 to 13 ms, without one |
| Processor, both participants | 5.4 to 5.7 % of a core | 4.0 % |
| Memory | 26 MB | 12 MB |
| Program | 30 MB | 9.6 MB |
| To build | clang 21 (Debian 12 has none), and a prebuilt WebRTC of 156 MB that the build script does not verify | cmake |
| Contains | FFmpeg (LGPL) and OpenH264 (patents), although only sound is used | neither |

**Decision: str0m, inside the gateway.** The reason for a helper process was the large C++ part, and that is gone; only libopus is C. The PTT watchdog keeps its own task, and what the voice part may do is decided by the gateway's core, as for a local request.

- The gateway speaks LiveKit's signalling itself, with LiveKit's published message definitions. Only what sound needs is implemented.
- A broken connection is never repaired, only replaced. The app does the same.
- The gateway needs outgoing UDP to the voice server. Voice over TCP, for sites that block UDP, is not included.

**Until a physical PTT adapter is verified, transmitting for a group is simulated**, like everything the gateway does with PTT today. Voice from a radio to the group is real.

## Decisions this changes

| Until now | New |
|---|---|
| No SIP, VoIP or WebRTC | WebRTC through LiveKit, only in `radlink-voice`, the app and (part 2) an optional part of the gateway |
| The centre cannot key a radio | Still true for the central overview. The voice server can lead to a transmission, but only where a local administrator has allowed it |
| Windows and Linux for both product lines (G-03) | Unchanged. The voice server is Linux only |

`DECISIONS.md` is updated together with the code.

## If something fails

| Failure | What happens |
|---|---|
| App loses the network while speaking | Microphone off and a warning tone at once; floor free after 3 s; reconnects by itself |
| Change from Wi-Fi to mobile data | Reconnects; a running transmission ends and has to be started again |
| `radlink-voice` is down | Nobody can speak and the app says so. No voice without floor control |
| LiveKit is down | `radlink-voice` refuses the floor and reports not ready |
| Update has an error | The app is a separate download, and the voice server is updated by hand. Neither touches installed gateways |

## Tests

- **Floor rules:** simultaneous requests, limit, lost holder, release of someone else's floor, removal while speaking, with a simulated clock.
- **Server:** real WebSocket clients against a real LiveKit container in CI: groups do not hear each other, a removed device is out at once and cannot return with its old LiveKit access, a sender without the floor is muted, restart.
- **App:** unit tests for state and button logic; in CI on an emulator: join, press, hear a generated tone, lose the network, screen off.
- **Real devices, by the owner:** a checklist for each model with button, screen off, one hour in a pocket, Wi-Fi to mobile, headset, battery over a shift. Results go into a table of tested models.
- Delay from microphone to loudspeaker, data use and battery use are measured and written down. No numbers are promised before that.

Part 1 is done when two real Android devices, one of them a PoC handheld, talk over mobile data with the screen off, and all automatic tests pass.

## Releases

- The APK is added to the existing GitHub release. The app needs its own Android signing key. **If it is lost, everybody has to reinstall the app**, so it is made once and backed up offline like the update key.
- The voice server is in a package of its own and is not updated automatically.
- Development needs a JDK and the Android SDK (several GB). Installing the SDK means accepting Google's licence terms.

## Left to the builder

Libraries for WebSocket and the QR code, the layout of the admin page, tone sounds, the exact split of the shared crate, the state file format, and whether the LiveKit API is called through its Rust crate or directly, depending on the dependency check.
