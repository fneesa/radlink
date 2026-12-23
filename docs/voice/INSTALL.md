# Installing the voice server

`radlink-voice` connects the RADLINK app on PoC handhelds and phones, and [radios on a gateway](https://github.com/fneesa/radlink/blob/main/docs/gateway/VOICE.md). It runs on **one Linux server that everybody can reach**, for example a small rented one. LiveKit carries the voice, Caddy gets the certificate; both come with the package.

## You need

- A Linux server (x86_64, Debian 12, Ubuntu 24.04 or newer) with a public IP address, and [Docker with Compose](https://docs.docker.com/engine/install/). It must be a machine you control: LiveKit could technically hear the voice.
- A domain name that points to it, for example `voice.example.org`.
- These ports open, in the firewall of the server **and** of the provider:

| Port | For |
|---|---|
| 443/tcp, 80/tcp | App, admin page, certificate |
| 7882/udp | Voice |
| 7881/tcp, 3478/udp | Voice where a network blocks UDP |

Radio sites and phones need no open port.

## Install

```bash
sha256sum -c radlink-voice-linux-x86_64.tar.gz.sha256
tar xzf radlink-voice-linux-x86_64.tar.gz && cd radlink-voice-linux-x86_64
./setup.sh voice.example.org     # prints the administrator token once
docker compose up -d --build
curl -s https://voice.example.org/readyz     # {"audit":true,"livekit":true}
```

## Add a device

1. Open `https://voice.example.org` and enter the administrator token.
2. Add a group, then a device. In the table, choose for each group whether the device *speaks*, *listens* or does not belong to it.
3. **Join code** shows a QR code and the same as 8 characters. It works once, for 15 minutes.
4. On the device, install the app, choose **Scan the QR code**, and allow the microphone and notifications.
5. In the settings of the app, choose **Let RADLINK work while the phone sleeps**, and set the PTT button. Then go through the checklist in [DEVICES](DEVICES.md).

**A device is lost or stolen:** choose *Remove*. It is out at once, and its token and voice access stop working.

## Connect a gateway

Enter a name for the gateway and the group its radios start in, choose **Connect a gateway**, and paste the link on the dashboard of the gateway. All its radios become devices, see [Radios in voice groups](https://github.com/fneesa/radlink/blob/main/docs/gateway/VOICE.md). The gateway and the voice server need a version that knows this; update the voice server first.

## People who may administer

Each line of `config/tokens` is `<admin|operator> <name> <hash>`. An operator can look and end a transmission; only an administrator can change devices and groups. The file is read again every two seconds, so removing a line works at once.

```bash
TOKEN=$(openssl rand -hex 32); echo "$TOKEN"          # give this to the person
echo "$TOKEN" | ./radlink-voice --hash-token          # put this in config/tokens
```

## Running it

| Task | How |
|---|---|
| Watch it | `/readyz` answers 503 if LiveKit does not work or the audit log cannot be written |
| Look at problems | `docker compose logs --tail 100` |
| Back up | The folders `config/` and `data/`. They contain secrets and names |
| Check the audit log | `./radlink-voice --verify-audit data/audit.jsonl` |
| Longest transmission | `floor_limit_secs` in `config/voice.toml`, 10 to 300, then `docker compose restart voice` |
| Update | Copy `config/`, `data/` and `.env` into the folder of the new version and start it there. The server does not update itself |

A restart ends running transmissions. The apps connect again by themselves.

## If it does not work

| The app says | Look at |
|---|---|
| *No connection* | Does `https://voice.example.org/healthz` open in the browser of the phone? If not: domain, port 443, certificate (`docker compose logs caddy`) |
| *Connecting…* and never *Connected* | The voice ports 7882/udp and 7881/tcp. The settings of the app show the last problem |
| *The voice server does not work* | `docker compose logs livekit` |
| *Not joined: this code is wrong or no longer valid* | Make a new code. After five wrong codes an address has to wait 15 minutes |
