# Gateway Operations (Linux)

The gateway is still a simulation: it has no physical PTT adapter. This guide covers running the service itself. The package has not been tried on a production machine yet.

## Install

Needs a 64-bit x86 system with systemd, a glibc at least as new as the CI build machine's, and `libasound2`.

```bash
sha256sum -c radlink-linux-x86_64.tar.gz.sha256
tar xzf radlink-linux-x86_64.tar.gz
sudo ./radlink-linux-x86_64/install.sh
sudoedit /etc/radlink/gateway.toml          # set the soundcard selectors
sudo systemctl enable --now radlink-gateway
curl -s http://127.0.0.1:8100/readyz
```

| Path | Content |
|---|---|
| `/usr/local/bin/radlink-gateway` | Program; the version before the last update is `radlink-gateway.previous` |
| `/etc/radlink/gateway.toml` | Configuration |
| `/etc/radlink/gateway.env` | Two generated tokens, readable by root only |
| `/var/lib/radlink/audit/` | Audit log |

Named credentials ([SECURITY](SECURITY.md)) go into `/etc/radlink/tokens`, set as an absolute path in `tokens_file`, owned by `root:radlink` with mode 640.

## Watch

- `systemctl status radlink-gateway` and `journalctl -u radlink-gateway`.
- `/healthz` means the process answers. `/readyz` returns 503 and names the subsystem that is not ready.
- `sudo -u radlink radlink-gateway --verify-audit /var/lib/radlink/audit/gateway-audit.jsonl` checks the audit chain.

## Update and roll back

Unpack the new archive, run `install.sh` again, then `sudo systemctl restart radlink-gateway`. Configuration, tokens and logs stay as they are. To roll back:

```bash
sudo mv /usr/local/bin/radlink-gateway.previous /usr/local/bin/radlink-gateway
sudo systemctl restart radlink-gateway
```

A restart releases PTT. Unknown configuration keys are errors, so an older version refuses a file that uses newer settings.

## Back up and restore

```bash
sudo systemctl stop radlink-gateway
sudo tar -C / -czpf radlink-backup.tar.gz etc/radlink var/lib/radlink   # contains the tokens: keep it private
sudo systemctl start radlink-gateway
```

To restore, run `install.sh` on the new machine, stop the service, unpack the archive with `sudo tar -C / -xzpf radlink-backup.tar.gz`, run `sudo chown -R radlink:radlink /var/lib/radlink` and `sudo chgrp -R radlink /etc/radlink`, verify the audit log, and start the service. The soundcard selectors may differ on another machine.

## Recovery

| Symptom | Meaning | Action |
|---|---|---|
| A radio shows `fault` | Its PTT release was not confirmed. **It may still be transmitting**; other radios stay locked | Switch the radio off or unplug its PTT. Check it, then clear the fault as admin |
| `audit: cannot be written` | The disk is full, failing or slower than 0.5 s. New TX is refused, releases work | Free or replace the disk; the gateway recovers by itself |
| `audio` not ready | A device is missing, ambiguous or delivers no samples | Check the cable and the selectors with `/api/audio/devices` |
| The service does not start | The log names the reason: configuration, tokens, or an audit file in use | Fix it; nothing transmits meanwhile |
| The machine lost power during TX | The software could not release PTT | Check the radio by hand |
