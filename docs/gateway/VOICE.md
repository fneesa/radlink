# Radios in Voice Groups

A conventional radio on a gateway can be a member of a voice group, together with PoC handhelds, phones and radios of other gateways. Nobody needs an extra device for that.

> **Not tested with a real radio.** What a radio receives goes to the group. What the group says is transmitted only by a radio with a [PTT adapter](PTT.md); for every other radio it is a simulation, and nothing is played to it.

## You need

- A voice server, see [Installing the voice server](../voice/INSTALL.md). The gateway only needs to reach it; it needs no open port itself.
- UDP from the gateway to port 7882 of the voice server. Unlike the app, the gateway has no way around a network that blocks UDP.
- A sound card that brings the received audio, with its level set so that silence stays clearly below speech.

## Set up

1. Set up the sound once on the gateway's computer, if you have not yet: `radlink-gateway --setup-audio`, see [Sound cards](INSTALL.md#sound-cards). Then restart the gateway.
2. On the admin page of the voice server, enter a name for the gateway, for example "Site 1", choose the group its radios start in, and choose **Connect a gateway**. Copy the link. It works once, for 15 minutes. Each gateway needs a name of its own.
3. On the dashboard of the gateway, log in as an administrator, paste the link under **Voice group**, and choose **Join**. Check the address in the question: from then on, everything the radios receive goes there.

All radios of the gateway are members now, "Site 1 Radio VHF" and so on. They connect by themselves after every start. The dashboard shows the group, who is speaking, and the last problem.

- **Another group, or only listening:** change it for each radio in the table of the voice server. A radio must be in **exactly one group**.
- **A radio was added to the gateway, or removed on the voice server:** choose *Join code* beside any radio of this gateway, or *Connect a gateway* with the same name, and join again. The other radios keep their names and groups.
- **Leave** on the dashboard ends the connection of all radios. Remove the devices on the voice server too if they shall not come back.

## Settings

Settings are only in `gateway.toml`, and need a restart. In particular, **nobody can make a radio transmit for the group from the dashboard**:

```toml
[voice]
allowed_server = "https://voice.example.org"
[[voice.radios]]
radio = 1
transmit = true
```

`allowed_server` is the only voice server that can be joined on the dashboard. It is optional as long as no radio has `transmit = true`: then you have to name the server whose groups may use your transmitter.

| Setting of `[[voice.radios]]` | Meaning |
|---|---|
| `transmit` | `true`: also transmit what the group says, through a [PTT adapter](PTT.md). Off unless you set it |
| `open_dbfs` | Sound above this level counts as speech, `-45` by default. The dashboard shows the present level |
| `hang_ms` | A pause in the speech may be this long, `600` by default |

## Without the dashboard

The voice server can also be set in `gateway.toml`. Then only the listed radios are members, each joins as a device of its own, and the dashboard cannot change that.

1. On the admin page of the voice server, add a device for the radio, and put it in exactly one group.
2. Add this to `gateway.toml`, and restart the gateway:

   ```toml
   [audio]
   capture = true

   [voice]
   server = "https://voice.example.org"
   [[voice.radios]]
   radio = 1
   ```

3. Get a join code for the device and use it on the gateway within 15 minutes:

   ```bash
   sudo radlink-gateway --join-voice 1 ABCD2345 --config /etc/radlink/gateway.toml
   ```

   On Windows, as administrator: `& "C:\Program Files\RADLINK\radlink-gateway.exe" --join-voice 1 ABCD2345 --data-dir C:\ProgramData\RADLINK`.

## How it behaves

- **From the radio to the group.** The gateway asks for the permission to speak as soon as it hears something. If somebody else is speaking, or the time limit is over, the radio is not forwarded until the channel was quiet once. A radio user gets no sign of that.
- **From the group to the radio.** The PTT is on only while the person with the permission really sends sound: it is released when they let go and their last words were transmitted, after one second without sound, when a connection is lost, and at `max_tx_secs`. A channel on which somebody is talking is not talked over.
- **The rules of the gateway stay in force**: one radio at a time, no audit no TX, emergency release. After an emergency release or a time limit, the same transmission does not start again. With the exclusive interlock, two radios in the same group cannot both transmit; only one of them does.
- The audit log names the speaker, for example `voice: Post 3`. For what a radio receives, the group sees the name of the radio: the gateway cannot know who is talking on the channel.
- Without the voice server the gateway goes on working, and tries to connect again. It does not count as "not ready".

To test without a radio, `POST /api/sim/rx` with `{"radio": 1, "active": true}` lets the group hear a tone until you send `false`. Real people hear it.

## Before you connect a radio

Everybody in the group hears what is said on the channel, wherever they are, and the other way round. Make sure that the people on the channel know this, and that your licence and the local rules allow forwarding and remote transmission. Noise that opens the squelch also takes the floor: use a tone squelch on a busy frequency.

**Never put two radios that hear each other into the same group if one of them may transmit**, for example two sites on the same frequency with overlapping coverage. The second radio repeats what the first receives, the first receives that again, and the channel stays busy until the time limit.
