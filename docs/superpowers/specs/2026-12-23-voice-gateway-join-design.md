# A Gateway Joins the Voice Groups With One Code — Design

Approved by the owner on 2026-12-23 (option A: the code is entered on the gateway's dashboard).

## Why

G-08: conventional radios on a gateway are members of the voice groups without extra devices. That works, but for **each radio** somebody has to add a device, edit `gateway.toml`, run a command with a code and restart. The owner wants gateways that anybody can set up.

## Goals

- One code for the whole gateway. After it is entered on the dashboard, all its radios are members, at once and after every start.
- No terminal, no file, no restart, if the sound is set up.
- Undone just as easily, on either side.

**Non-goals:** discovery of voice servers, choosing groups on the gateway, a list of gateways on the voice server beyond the devices.

**Anti-goal:** a stolen dashboard token that makes a radio transmit what strangers say.

## Approaches

| | For | Against |
|---|---|---|
| **A. Code on the gateway's dashboard (chosen)** | No terminal | A stolen admin token could send what the radios receive to another server |
| B. One command on the gateway's computer | Only somebody at the computer can do it | Needs a terminal |

Against the risk of A: only an administrator may join; every attempt, also a failed one, is in the audit log with the server's address; the dashboard shows the address and asks first, and always shows where the sound goes.

## On the voice server

*Connect a gateway* asks for a name, for example "Site 1", and the group its radios start in, and makes a code: 8 characters, once, 15 minutes, like the code of a device. It also shows a link to paste, `radlink://gateway?server=…&code=…`.

`POST /v1/join-gateway` `{"code", "radios": [{"radio": 1, "name": "Radio VHF"}]}` makes one device for each radio, "Site 1 Radio VHF", which may speak in the starting group, and answers with a token for each. Afterwards each radio is an ordinary device: its group and rights are changed in the table, and it can be removed.

- A device remembers its gateway and radio number. **Joining again** with a code for the same name gives the existing devices new tokens, keeps their names and groups, and adds only what is new.
- A code for a phone does not work for a gateway and the other way round. Trying that says so, and does not use up the code.
- 1 to 16 radios. All of them are stored, or none.

## On the gateway

- `POST /api/voice/join` `{"server", "code"}` and `POST /api/voice/leave`, administrators only, rate limited, audited.
- The result is **not** written to `gateway.toml`: the Linux service cannot write there, and shall not. Server and tokens go to `voice.json` beside the audit log, mode 0600.
- `[voice] server` in `gateway.toml` stays as it was, with `--join-voice`. If it is there, the dashboard cannot join or leave.
- `[voice]` without `server` holds only settings for radios. **`transmit = true` can still only be set there**, so nobody can make a radio transmit for a group from the dashboard.
- A radio with `transmit = true` needs `[voice] allowed_server` too, the only server that the dashboard can join then. Otherwise a stolen token could move the gateway to a strange server whose people would use the transmitter. (Found in review on 2026-12-23.)
- Each radio connects within a second of joining. Leaving, or joining another server, ends the old connections and releases the PTT.
- Without `[audio] capture = true` the group would hear nothing; joining is refused and says how to set up the sound. `--setup-audio` switches it on when it saves the cards.
- A damaged `voice.json` does not keep the gateway from starting: it says so and offers to join again.

## If something fails

| Failure | What happens |
|---|---|
| `voice.json` cannot be written | Found out before the code is used |
| The server cannot be reached, is too old, or refuses the code | Nothing changes; the reason is shown |
| The gateway is removed on the server | The radios are out at once; the dashboard says to join again |
| A radio is added to the gateway later | It is shown as not joined; a new code for the same name adds it |

## Tests

Registry and HTTP tests on the server; on the gateway against a real voice server: join, speak and listen in the group, restart, leave, join elsewhere, wrong kinds of code, damaged and unwritable file, roles. Both pages in a browser.
