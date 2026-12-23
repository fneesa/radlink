# Gateway Security

## Threat model

| Threat | Handling |
|---|---|
| Someone on the network sends commands | Only local addresses are bound by default; every API call needs a bearer token |
| Token read from the network | The gateway has no TLS. A non-local `--addr` is refused unless `remote_access = "behind_tls_proxy"` is set, which is the operator's statement that a TLS proxy is in front |
| Token leaks | Named credentials can be revoked while running. Tokens are never logged; the token file holds only SHA-256 hashes |
| Operator exceeds their role | Each action has a minimum role: viewing, TX and release need operator; configuration, audit export and clearing a fault need admin |
| Command flood | 20 requests per 10 s and identity for TX, simulation and admin checks. **Releases are never limited** |
| Another website uses the dashboard | No cookies and no CORS; strict Content-Security-Policy; framing is denied |
| The central overview or its database is taken over | It can neither key a radio nor change a gateway. A configuration proposal is applied only by an administrator on the gateway, who sees the difference first; access, network, archive and alert settings are refused in proposals |
| Webhook address leaks | It is kept in a file of its own and never logged; only `https://` may leave the machine, and redirects are not followed |
| Audit log edited afterwards | Hash chain, checked with `--verify-audit` |

Not covered: an attacker with write access to the machine (they can rebuild the whole hash chain or cut records off the end; ship the log elsewhere if that matters), replay by someone who already has a token, and per-IP limits (do that in the proxy).

`/healthz` and `/readyz` need no token. They show the state of each subsystem, but no names, devices or error texts.

## Credentials

The two environment tokens are shared: the operator name comes from the `X-Operator` header and is only a claim. For a name the audit can rely on, use a token file:

```bash
TOKEN=$(openssl rand -hex 32)                       # give this to the person
echo "$TOKEN" | radlink-gateway --hash-token        # put this in the file
# configs/tokens:  operator dewi <hash>
chmod 600 configs/tokens
```

Set `[auth] tokens_file = "configs/tokens"`. The file is re-read every 2 seconds: change a hash to rotate, delete a line to revoke. The environment tokens become optional, but if they are set they stay valid until a restart. If the file becomes invalid the previous credentials stay valid and the problem is audited, so **check that a revocation was accepted** (`token file reloaded` in the audit).

## Voice server

The voice server is a separate program for the open internet, so other rules apply than for the gateway. It cannot connect to a gateway: a gateway connects to it, as a member like a phone.

| Threat | Handling |
|---|---|
| Guessing a join code | A code works once, for 15 minutes. Five wrong codes block the address for 15 minutes |
| A device is lost or stolen | *Remove* ends its connection, its token and its voice access |
| Someone speaks without permission | The server decides who may speak. The app plays only the device that it names; a changed app can hear its group, but is not played by the others |
| A phone vanishes while speaking | The permission ends after 3 seconds unless the app renews it, and at the time limit in any case |
| The connection is read on the way | HTTPS and encrypted voice; the app refuses anything else. LiveKit itself could hear the voice, so run it on your own machine |
| LiveKit is reached directly | It listens on `127.0.0.1`; from outside only `/rtc` and the voice ports are open |
| A false app or update | The app only shows that there is a new version. Android accepts it only with the same signing key |

### Radios in voice groups

If a radio may transmit what its group says (`transmit = true`, off by default), then whoever administers the voice server decides who can make it transmit. The gateway still applies its own rules: interlock, time limit, audit, emergency release. This can only be allowed in `gateway.toml`, not on the dashboard and not by a proposal from the centre.

Whoever has the token of an administrator can join another voice server on the dashboard, and so **send what the radios receive to a stranger**. Every attempt is in the audit log with the address of the server, the dashboard always shows where the sound goes, and `[voice] allowed_server` in `gateway.toml` makes every other server impossible. Set it if you know your voice server. A radio with `transmit = true` requires it, so that a stolen token cannot give your transmitter to strangers.

The tokens of the radios are in `voice.json` beside the audit log, or in `voice-<radio>.token` beside the configuration if they joined with `--join-voice`, readable for the service only. Removing the devices on the voice server makes them useless.

## Audit log

- One JSON object per line: sequence, UTC time, kind, radio, operator, request ID (`correlation_id`, also in the `x-request-id` response header), gateway ID, version, run ID, previous hash, hash.
- Rotates at 10 MiB and keeps 10 old files (`.1` is the newest). Older files are deleted; copy them away if you must keep them longer.
- Only one gateway can use a file (`.lock`).
- If storage fails or takes longer than 0.5 s, new TX is refused, and a TX that could not be recorded is released again.
- `GET /api/audit/export` (admin) returns recent events with operator names replaced by pseudonyms.

## Deployment checklist

1. Keep the gateway on `127.0.0.1`; add a TLS proxy only if remote access is needed.
2. Use one named credential per person.
3. Let the service manager stop the gateway with SIGTERM. PTT is released at once. With a [serial PTT adapter](PTT.md), the system also releases it after a crash or SIGKILL. A frozen computer cannot: set a time limit in the radio.
   A radio with `transmit = true` transmits what anybody with the right to speak in its group says, from anywhere. Check the members of the group before you switch it on.
4. Monitor `/readyz` and run `--verify-audit` regularly.
