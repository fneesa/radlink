# Hardware Verification — Gateway (stage 0)

Audit date: 2026-12-07. No transmit. No radio or USB soundcard was connected to the audit machine.

## 1. Facts (measured on the audit machine)

| Item | Result |
|------|--------|
| OS | Ubuntu 24.04.5 LTS (not Debian), kernel 7.0.0-44-generic |
| Virtualisation | `kvm` (a QEMU USB tablet is visible, so it is a VM) |
| CPU / RAM / Disk | 4 cores / 12.6 GB (~7.4 GB available) / 81 GB free |
| Rust | rustc/cargo 1.100.0; installed targets: linux-gnu, windows-gnu, windows-msvc |
| ALSA sound cards | 1 card: Intel HDA (virtual). **No USB soundcard.** |
| `aplay`/`arecord` | present |
| ALSA headers (`libasound2-dev`), `pkg-config` | installed 2026-12-07 (ALSA 1.2.11); CPAL 0.18 compiles |
| USB | only root hubs and the QEMU tablet. **No radio/cable/soundcard.** |
| Serial ports | no `/dev/ttyUSB*`, `/dev/ttyACM*` |
| User groups | not in `audio` |
| PostgreSQL | client and service exist on this machine. Not touched; used by another project, so the gateway will only use its own database/role with approval |
| systemd | present |

## 2. Assumptions (not yet proven)

- The pilot machine will be Debian on a Proxmox VM; this audit machine is Ubuntu. Passing a USB soundcard through to the VM has not been tested.
- Two USB soundcards can be told apart stably (by-path/serial). There is no device yet to prove it.

## 3. Unknown, needed from real hardware (blockers)

Per SCOM FC10 PRO radio (and DSR as an evaluation target). Nothing is filled in from guesses; everything is `UNVERIFIED`.

| # | Question | Status |
|---|----------|--------|
| 1 | Hardware revision and firmware | UNVERIFIED |
| 2 | Accessory connector type and pinout (MIC, SPK, PTT, GND) | UNVERIFIED |
| 3 | Audio output level (speaker/line) and input level (mic), impedance | UNVERIFIED |
| 4 | PTT method and electrical limits (voltage/current) of the interface | UNVERIFIED. The gateway supports USB serial adapters, see [PTT](PTT.md) |
| 5 | Is isolation/attenuation needed between the soundcard and the radio? | UNVERIFIED |
| 6 | Is there a programming/control protocol? (decides automatic vs manual tone path) | UNVERIFIED |
| 7 | VOX/squelch behaviour for RX detection | UNVERIFIED |
| 8 | Two USB soundcards: model, stable serial/by-path, Proxmox passthrough | UNVERIFIED |
| 9 | Antenna configuration (Mode A/B), combiner rating if Mode B | UNVERIFIED |
| 10 | Frequency/power licensing in the operating region | not stated |

## 4. Before further gateway stages

1. Answer G-03 points 1–4 in `DECISIONS.md`.
2. Provide documentation/photos of the FC10 PRO connector, or allow a controlled measurement.

## 5. Audio enumeration findings (2026-12-07, audit machine, no USB soundcard)

- CPAL/ALSA reports one physical card as many "devices" (`alsa:front:CARD=Intel`, `surround40:`, `surround51:`, etc.), plus `alsa:default`, `alsa:pipewire`, `alsa:null`.
- As a result, the `name_contains`/`by_path` selectors on a real USB soundcard will almost certainly return `ambiguous` (several PCMs for the same card). Not handled yet: a rule for choosing one PCM per card (e.g. only `hw:`/`plughw:`) is needed after testing with a real USB soundcard. Until then an `ambiguous` result is refused, not picked at random.
- **Since then:** one endpoint per card is chosen, and on Linux place and serial number are read from `/sys/class/sound`; see [Installing](INSTALL.md#sound-cards). Still not tested with a real card.
- `usb_serial` and `by_path` only match the ID/address reported by CPAL; it is not proven that they carry the USB serial.

## 6. Endpoint selection rule (2026-12-22, still unverified on real hardware)

- If every match belongs to ONE ALSA card, the best PCM is chosen in the order `plughw`, `hw`, `sysdefault`, `front`. Matches on two cards, or two subdevices of one card, are still refused as ambiguous.
- CPAL lists each ALSA card by name and again by index (`CARD=0`). The index aliases are ignored when the named card also matches.
- WASAPI endpoint IDs do not name the physical card, so nothing is merged on Windows.

## 7. Test record template

A capability may only move to `partial`/`supported` with a completed record. One record per capability, not per radio model. A build, a detected device or a simulation is not evidence.

| Field | Value |
|---|---|
| Capability (enumerate / capture / playback / PTT / identify / read / write) | |
| Radio model, hardware revision, firmware | |
| Interface or soundcard, USB ID | |
| OS and version, CPU architecture, driver version | |
| RADLINK version and commit | |
| Steps, expected result, observed result | |
| Failure tests (unplug during use, stuck PTT, process killed during TX) | |
| Result: pass / fail / blocked / not tested | |
| Tester, date, link to logs | |

**Nothing has been tested on real hardware yet, so there are no records.**
