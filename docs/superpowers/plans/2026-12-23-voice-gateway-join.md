# Joining With One Code Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans, inline (the owner's choice for this project). Steps are RED, GREEN, commit.

**Goal:** An administrator makes all radios of a gateway members of a voice group by entering one code on the gateway's dashboard.

**Architecture:** `radlink-voice` gets a second kind of code that creates one device per radio. `radlink-gateway::voice::joined` stores the result; every radio has a task that follows it through a `watch` channel.

**Tech Stack:** Rust, Axum, plain JavaScript. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-23-voice-gateway-join-design.md`

## Global Constraints

- Repository in English.
- `transmit` comes only from `gateway.toml`. A gateway that has not joined behaves as before.
- `gateway.toml` with `[voice] server` and state files of the voice server from v0.1.45 keep working.
- `cargo clippy -D warnings`, all tests with LiveKit and PostgreSQL.

## Review Focus

1. Joining another server while a radio transmits for the old one: PTT released, no sound to the old one (Task 3).
2. The code is used up but the tokens cannot be stored (Task 3).
3. Names: longer than 40 characters together, or used already (Task 1).
4. The gateway has another set of radios than when it joined (Tasks 1, 3).
5. A server address that is not HTTPS, or a link with a foreign address (Tasks 3, 4).

## Tasks

### Task 1: Registry — `crates/radlink-voice/src/registry.rs`

**Produces:** `Device.gateway: Option<GatewayRadio { name, radio: u8 }>`; `new_gateway_code(&mut self, name, group, now) -> Result<String, String>`; `join_gateway(&mut self, code, radios: &[(u8, String)], address, now) -> Result<Vec<(u8, Id, String)>, JoinError>`; `JoinError::Kind`.

- [ ] Tests: one device per radio with its own token, speaking in the group; joining again keeps names, groups and IDs, replaces tokens, adds a new radio; another gateway is not touched; a long or used name is made to fit; the wrong kind of code is `Kind`, still works and is not counted; removing the group ends its codes; an old state file is read.
- [ ] Implement, commit.

### Task 2: Voice server — `server.rs`, `static/admin.*`

**Produces:** `POST /api/gateways/code {name, group} -> {code, link}`, `POST /v1/join-gateway -> {gateway, server, radios: [{radio, device, token}]}`; `gateway` in `/api/state`.

- [ ] Tests: the link; roles; the whole exchange; 0, 17 or repeated radios are refused with the code intact; both wrong kinds are 409; the audit log names the administrator and the gateway, never a token.
- [ ] Admin page: *Connect a gateway*, link with *Copy*; *Join code* of such a device makes one for its gateway.

### Task 3: Gateway — `radlink-config`, `voice/joined.rs`, `voice/mod.rs`, `main.rs`

**Produces:** `VoiceConfig.server: Option<String>`; `Store::{open, join, leave, watch, json}`; the two paths; `voice` in `/api/status`.

- [ ] Tests as in the spec, "Tests".
- [ ] `--setup-audio` sets `capture = true`.

### Task 4: Dashboard and documents

- [ ] Card *Voice group*: form, question with the address, members, *Leave*. Look at both pages in a browser.
- [ ] VOICE, SECURITY, DECISIONS (G-10), README, voice/INSTALL, example configuration.

### Task 5: Everything together

- [ ] Whole suite, clippy (also for Windows), self-review, pull request.
