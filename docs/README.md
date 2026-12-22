# RADLINK Documentation

One repo, three product lines (decisions G-01..G-08). Flow: a radio is configured in **Programming**, then pointed at the **Gateway**. **Voice** connects PoC handhelds and phones, and the radios of a gateway can be members of its groups.

## Programming (configure radios; Windows desktop + web on Linux/Windows)
Status: stage 1 is built and tested only with mocks and build checks; it has not been run with a real cable or radio.

| Document | Contents |
|---|---|
| [00 — PRD and summary](programming/00-prd-summary.md) | Goals, scope, requirements, facts vs hypotheses |
| [01 — Architecture and detection flow](programming/01-architecture-and-detection-flow.md) | Components, One-Plug sequence, state machine, workspace, framework evaluation (GPUI chosen) |
| [02 — Compatibility database schema](programming/02-compatibility-database-schema.md) | Entities, fields, status rules |
| [03 — Rust trait contracts](programming/03-trait-contracts.md) | Interface sketches |
| [04 — Test plan](programming/04-test-plan.md) | Unit, mock, HIL, pass criteria |
| [05 — Risks and decisions](programming/05-risks-and-decisions.md) | Decisions, open questions, risks |

## Gateway (VHF/UHF bridge, base station; Linux + Windows)
Status: stage 1 (logic + mocks + a simulated server). No hardware integration.

| Document | Contents |
|---|---|
| [DECISIONS](gateway/DECISIONS.md) | Locked decisions, cross-OS impact, status |
| [SECURITY](gateway/SECURITY.md) | Threat model, credentials, network deployment, audit log |
| [INSTALL](gateway/INSTALL.md) | Windows, Linux, Proxmox VM or container; choosing sound cards |
| [OPERATIONS](gateway/OPERATIONS.md) | Install as a service on Linux and Windows, update, backup, recovery |
| [VOICE](gateway/VOICE.md) | Radios as members of voice groups, together with PoC handhelds and phones |
| [CENTRAL](gateway/CENTRAL.md) | Several gateways on one page, configuration proposals, messages about problems |
| [AUDIT-2026-12-22](gateway/AUDIT-2026-12-22.md) | Technical audit follow-up: what was confirmed, fixed and left open |
| [HARDWARE-VERIFICATION](gateway/HARDWARE-VERIFICATION.md) | Stage 0 audit: facts, assumptions, blockers |

## Voice (app for Android PoC handhelds and phones; server on Linux)
Status: tested with emulators and a real LiveKit. No real handheld yet.

| Document | Contents |
|---|---|
| [INSTALL](voice/INSTALL.md) | Server, adding devices, running it, finding problems |
| [DEVICES](voice/DEVICES.md) | What can run the app, the PTT button, checklist and tested models |
| [PRIVACY](voice/PRIVACY.md) | What is stored, where and how long |
| [Design](superpowers/specs/2026-12-22-radlink-client-design.md) | Why it is built this way, and the next parts |

Shared principles: passive detection/probing, honest status, compatibility only from test evidence, no automatic TX.
