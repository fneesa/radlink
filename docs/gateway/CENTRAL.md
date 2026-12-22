# Several Gateways

`radlink-gateway --central` shows all gateways on one page, sends a message when one has a problem, and lets an administrator propose a configuration. It is optional: every gateway works without it.

![Overview with one gateway that has no sound card and one that is offline](../images/central.png)

```mermaid
flowchart LR
  G1[gateway site-1] -->|status, audit log| DB[(PostgreSQL)]
  G2[gateway site-2] -->|status, audit log| DB
  DB --> C[central overview]
  C -->|proposal| DB
  C -->|problem| W[webhook]
```

- Gateways connect to the database, never the other way round. **No gateway needs an open port.**
- **The centre cannot key a radio** and has no function for it. Radios are controlled at the gateway's own dashboard.
- **The centre cannot change a gateway.** It stores a proposal; a person applies it on the gateway's computer.

## Set up

1. Set up the [central archive](OPERATIONS.md#central-archive-postgresql) and connect every gateway to it. Each needs its own `gateway_id`.
2. Create a database login for the centre. It can read everything and add proposals, nothing else:

   ```bash
   psql -d radlink -c 'CREATE ROLE central LOGIN IN ROLE radlink_central'
   psql -d radlink -c '\password central'
   ```

3. On the computer for the overview, install the Linux package as usual (`install.sh`); `radlink-gateway.service` can stay off there. Then:

   ```bash
   cd radlink-linux-x86_64
   sudo install -m 0640 -o root -g radlink central.example.toml /etc/radlink/central.toml
   sudo install -m 0640 -o root -g radlink /dev/null /etc/radlink/central-database-url
   sudo install -m 0640 -o root -g radlink /dev/null /etc/radlink/central-tokens
   sudoedit /etc/radlink/central.toml            # use the full paths of these two files
   sudoedit /etc/radlink/central-database-url    # postgres://central:<password>@db.example.org/radlink
   openssl rand -hex 32                          # a token for one person; then its hash:
   radlink-gateway --hash-token                  # paste the token, press Enter
   sudoedit /etc/radlink/central-tokens          # admin dewi <hash>
   sudo systemctl enable --now radlink-central
   ```

4. Open <http://127.0.0.1:8200> there, or through an SSH tunnel. As with a gateway, another address needs a TLS proxy and `remote_access = "behind_tls_proxy"`.

On Windows, run `radlink-gateway.exe --central --config <file>` in a console; there is no Windows service for it.

| Role | May |
|---|---|
| `operator` | See gateways, radios and events |
| `admin` | Also read configurations and propose changes |

## Read the overview

Gateways report every 15 seconds. One without a report for `offline_after_secs` (90) is **offline**: switched off, or without a connection to the database. The centre cannot tell which. What it said last is marked "last known".

A gateway that is taken out of service stays in the list until the database owner removes it: `DELETE FROM radlink.config_proposals WHERE gateway = 'site-3'; DELETE FROM radlink.gateways WHERE gateway = 'site-3';`. Its audit records stay.

## Change a configuration

1. In the overview, open *Configuration*, edit it, say why, and choose *Propose*. Mistakes are refused at once.
2. The gateway's dashboard shows that a proposal is waiting. On the gateway's computer:

   ```bash
   sudo radlink-gateway --apply-proposal --config /etc/radlink/gateway.toml
   sudo systemctl restart radlink-gateway
   ```

   On Windows, in an administrator PowerShell: `& "C:\Program Files\RADLINK\radlink-gateway.exe" --apply-proposal --data-dir C:\ProgramData\RADLINK`, then `Restart-Service RadlinkGateway`.

The command shows what would change and asks before it writes. The previous file stays as `gateway.toml.bak`; comments are only there.

- **Conflict:** if the gateway's configuration was changed after the proposal was made, the proposal is refused. Load the current one in the overview and propose again.
- Only the newest proposal counts.
- `gateway_id`, `[auth]`, `[network]`, `[archive]`, `[alerts]` and `[voice]` can only be changed on the gateway.

## Messages about problems

The centre and each gateway can call a webhook. Usually the centre is enough, and only it can notice that a gateway is off. With both you get some messages twice.

```toml
[alerts]
url_file = "/etc/radlink/alert-url"   # a file with the https:// address, mode 0640, root:radlink
format = "json"                       # {"text": ..., "content": ..., "source": ...}, or "text" for the plain message
```

Test it with `radlink-gateway --test-alert --config /etc/radlink/gateway.toml`, or for the centre with `--test-alert --central --config /etc/radlink/central.toml`.

| Message | From |
|---|---|
| A gateway is offline | centre |
| A gateway is not ready (PTT, audio, audit log or watchdog), or works again | both |
| Audit records were modified or are missing (checked every hour) | centre |
| The database is not available, so nothing is watched | centre |

A problem is reported after 30 seconds, once, and again when it is over. If the address does not answer, sending is repeated for about two hours. After a restart, a problem that still exists is reported again. **Nothing reports that the centre itself is down**; let another monitor check its `/readyz`.

## Limits

- A gateway login could write a false status for another gateway. Give logins only to computers you trust.
- Tested with two gateways, one database and a local webhook on one Linux computer, and in CI with PostgreSQL 17. Not tested with a chat service or with many gateways.
