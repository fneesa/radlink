# A real PTT: USB serial (RTS/DTR), and the voice of the group on the radio

Approved by the owner on 2026-12-23 ("serial USB"), for SCOM FC10 PRO radios. Follows decision G-08.

## Why

A conventional radio on a gateway can already be heard in a voice group. The way back is a simulation: nothing keys the radio and nothing is played to it. Without that way back the radio is not a real member.

## Goals

1. The gateway keys a radio through the RTS or DTR line of a USB serial adapter.
2. While the group keys the radio, the radio hears the voice of the group.
3. Everything stays off until the owner configures it, and every existing rule stays in force.

Not goals: CM108 GPIO, VOX, audio from one radio to the other on the same gateway (`controlled_bridge`), any statement about the pins of the FC10 PRO. Its connector is not documented anywhere we found, so its status stays `UNVERIFIED` until it is measured.

## Approaches

| | For | Against |
|---|---|---|
| **Serial RTS/DTR** (chosen) | Common adapters with a sound card use it (Digirig Mobile: RTS, AIOC: DTR). The kernel lowers the lines when the program dies | Linux raises both lines for a moment when a port is opened |
| CM108 GPIO | No serial port | Fewer adapters; the pin stays on when the program dies. Can be added later |
| VOX | No wiring | Any sound transmits, the beginning is cut off, and the gateway cannot release the PTT |

## How it works

**Configuration.** `[radios.ptt] kind = "serial"`, `port`, `line = "rts" | "dtr"`, `lead_ms = 200`. `line` has no default, because a wrong guess means a radio that does not transmit, or one that always does. A port must have a name that stays the same: `/dev/serial/by-id/...`, `/dev/serial/by-path/...` or `COMn`. `/dev/ttyUSB0` is refused, since it can be another adapter after the next start. Two radios cannot share a port. The central overview cannot propose a change of the PTT.

**The line.**
- The port is opened once and stays open. Right after opening, the PTT line is lowered, then the other one.
- Nobody else may open it meanwhile, and closing it lowers the lines (`HUPCL`), so that a crash or `kill -9` releases the PTT.
- A USB adapter that hangs can block a call for seconds. Each line therefore has its own thread; after 0.5 s without an answer the line counts as failed, and the gateway goes on serving the other radios.
- Once a second the wanted state is written again. This finds an unplugged adapter while nobody transmits. When it is back, the radio is usable again; if it was unplugged while transmitting, other radios stay locked until its line confirms the release (existing rule).

**The voice.**
- Played only while the group keys this radio, only for a physical PTT, and only from the person who has the permission.
- `lead_ms` of silence come first: a radio needs a moment until it transmits. The same delay evens out the network.
- When the person lets go, the PTT stays on until the delayed rest has been played, at most `lead_ms` + 1 s. Somebody who speaks meanwhile is transmitted right after that, from the beginning, with a record of their own.
- If the sound output does not run, the radio is not keyed; if it stops, the PTT is released. A carrier without voice only blocks the channel.
- Two radios can share a stereo card, as for receiving.

**Tools.** `--list-serial` shows the ports with their stable names. `--test-ptt <radio>` keys the radio for one second, after a typed confirmation, with the same checks and the audit log. It needs a stopped gateway, because the log can be used only once.

**Dashboard.** Says which radios really transmit; their TX button asks first.

## Limits

- Software cannot release the PTT if the computer freezes with power on. The time limit of the radio itself (TOT) has to be set, too.
- Opening the port can key the radio for some milliseconds. This happens at the start of the gateway and after plugging in.
- Programs that try out every serial port (ModemManager) can key a radio before the gateway has opened the port.

## Proof

Rules with fake ports. The real Linux drivers with an emulated FTDI adapter in a VM: which line changes when, unplugging while transmitting, `kill -9`. The voice end to end with a real voice server and LiveKit. No hardware: a real adapter and an FC10 PRO are tested by the owner, with the record from HARDWARE-VERIFICATION.
