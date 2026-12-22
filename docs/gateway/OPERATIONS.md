# Gateway Operations

No real radio has been tested, and transmitting is a simulation unless you [set up a PTT adapter](PTT.md). This guide covers running the service itself. The Linux package has only been installed in a Debian 13 virtual machine; the Windows installer is tested in CI on Windows Server 2025 only.

The commands below are for Linux. For Windows, see [Windows](#windows).

## Install

Needs a 64-bit x86 system with systemd, glibc 2.36 or newer (Debian 12, Ubuntu 24.04), and `libasound2`, which `install.sh` adds if it is missing. For Proxmox and for the choice of sound cards see [Installing](INSTALL.md).

```bash
sha256sum -c radlink-linux-x86_64.tar.gz.sha256
tar xzf radlink-linux-x86_64.tar.gz
sudo ./radlink-linux-x86_64/install.sh
sudo radlink-gateway --setup-audio --config /etc/radlink/gateway.toml   # choose the sound cards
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
- `[alerts]` in `gateway.toml` sends a message when the gateway is not ready; see [Several gateways](CENTRAL.md#messages-about-problems).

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

To restore, run `install.sh` on the new machine, stop the service, unpack the archive with `sudo tar -C / -xzpf radlink-backup.tar.gz`, run `sudo chown -R radlink:radlink /var/lib/radlink` and `sudo chgrp -R radlink /etc/radlink`, verify the audit log, and start the service. Another machine has other sound cards: run `--setup-audio` again.

## Recovery

| Symptom | Meaning | Action |
|---|---|---|
| A radio shows `fault` | Its PTT release was not confirmed. **It may still be transmitting**; other radios stay locked | Switch the radio off or unplug its PTT. Check it, then clear the fault as admin |
| `audit: cannot be written` | The disk is full, failing or slower than 0.5 s. New TX is refused, releases work | Free or replace the disk; the gateway recovers by itself |
| `ptt` not ready | The serial adapter of a radio is missing or does not answer; the reason is shown behind it | See [Keying a radio](PTT.md#known-limits). The radio comes back by itself |
| `audio` not ready | A device is missing, ambiguous or delivers no samples | Check the cable and the selectors with `/api/audio/devices` |
| The service does not start | The log names the reason: configuration, tokens, or an audit file in use | Fix it; nothing transmits meanwhile |
| The machine lost power during TX | The software could not release PTT | Check the radio by hand |

## Central archive (PostgreSQL)

Optional. Each gateway can copy its audit log to one PostgreSQL (14 or newer), so that several gateways can be searched in one place and a stolen or broken machine does not take the log with it. The local file stays the one that counts: without the database the gateway works as before and catches up later.

1. As the database owner, load `schema.sql` (in the Linux archive and in the Windows program folder) and create one login per gateway:

   ```bash
   createdb radlink
   psql -v ON_ERROR_STOP=1 -d radlink -f schema.sql
   psql -d radlink -c 'CREATE ROLE gateway_01 LOGIN IN ROLE radlink_writer'
   psql -d radlink -c '\password gateway_01'
   ```

2. Give every gateway its own `gateway_id`. Two gateways with the same one mix their records.
3. Put the URL in a file that only the service can read, because it contains the password:

   ```bash
   sudo install -m 0640 -o root -g radlink /dev/null /etc/radlink/database-url
   sudoedit /etc/radlink/database-url    # postgres://gateway_01:<password>@db.example.org/radlink
   ```

   On Windows use `C:\ProgramData\RADLINK\database-url`; the folder is already closed to other users.
4. Add this to `gateway.toml` and restart the gateway:

   ```toml
   [archive]
   url_file = "/etc/radlink/database-url"     # Windows: 'C:\ProgramData\RADLINK\database-url'
   # ca_file = "/etc/radlink/db-ca.pem"       # if the server's certificate is from your own CA
   ```

The dashboard then shows "central archive". To see all gateways on one page, continue with [Several gateways](CENTRAL.md). Any connection that leaves the machine uses TLS with a checked certificate; the URL cannot turn that off.

- **After an update:** if the dashboard says that a newer schema is needed, load the new `schema.sql` again. It keeps all data, and older gateways keep working with it. Until then records are kept locally.
- **Check the archive:** `SELECT * FROM radlink.audit_problems;` as the owner. It recomputes every hash and is empty if nothing was modified or is missing.
- Gateway logins can add records but not change or delete them. Every login can read the records of the other gateways and could add records under another name; the hash chain is not a signature.
- If the database is away for so long that the local log rotates out (about 110 MB), those records are lost to the archive. The dashboard and `audit_problems` say so.
- `radlink.config_history` holds each configuration a gateway has run with, without tokens or passwords.
- Nothing is ever deleted from the archive. Back it up with `pg_dump`.

## Windows

Needs 64-bit Windows 10 or later. Run `radlink-setup-x64.exe` and choose Programming, Gateway or both. The installer is **not code-signed**, so SmartScreen warns about an unknown publisher: compare the file with `SHA256SUMS.txt` first. `/VERYSILENT /SUPPRESSMSGBOXES` installs without questions; exit code 10 means the files are installed but the service could not be set up.

| Path | Content |
|---|---|
| `C:\Program Files\RADLINK` | Programs |
| `C:\ProgramData\RADLINK\gateway.toml`, `tokens` | Configuration and token hashes |
| `C:\ProgramData\RADLINK\FIRST-LOGIN.txt` | The two generated tokens. Store them, then delete the file |
| `C:\ProgramData\RADLINK\audit` | Audit log |
| `C:\ProgramData\RADLINK\logs\service-error.txt` | Why the service last failed |
| `%LOCALAPPDATA%\RADLINK\logs` | Log of the desktop app |

Only administrators and the service can open the data folder, so use an administrator PowerShell:

```powershell
Stop-Service RadlinkGateway
& "C:\Program Files\RADLINK\radlink-gateway.exe" --setup-audio --data-dir C:\ProgramData\RADLINK   # choose the sound cards
Start-Service RadlinkGateway
Invoke-WebRequest http://127.0.0.1:8100/readyz -SkipHttpErrorCheck   # PowerShell 7
& "C:\Program Files\RADLINK\radlink-gateway.exe" --verify-audit C:\ProgramData\RADLINK\audit\gateway-audit.jsonl
```

- The service `RadlinkGateway` runs as `NT SERVICE\RadlinkGateway`, not as SYSTEM. It can write only to `audit` and `logs`. After a crash Windows restarts it twice, then leaves it stopped.
- **Update:** happens by itself, see [Automatic updates](#automatic-updates). To update by hand, run the newer installer. It stops the service, which releases PTT, and keeps configuration, tokens and logs. If the task to start the gateway is cleared, start it yourself afterwards.
- **Back up:** stop the service, copy `C:\ProgramData\RADLINK` to a private place, start it again. **Restore:** copy it back and run `radlink-gateway.exe --install-service --start`, which also sets the permissions again.
- **Uninstall** keeps `C:\ProgramData\RADLINK`.

### Automatic updates

The installer creates the scheduled task `RADLINK Update`. It looks for a new release two minutes after start-up and then every hour; without a network it catches up as soon as there is one.

- Every change on `main` that passes all CI checks, except pure documentation, becomes a release. Computers that are online have it within about an hour.
- An update is installed only if its description is signed with the RADLINK key and the installer matches it byte for byte. Older versions are never installed.
- It waits while a radio is transmitting or RADLINK Programming is open. Transmission is only seen at the default address `127.0.0.1:8100`; elsewhere the service still releases PTT when it stops.
- The gateway is away for a few seconds during an update. A service you stopped yourself stays stopped.
- If the new version does not start or does not keep running for 15 seconds, the previous programs come back and that version is tried again a day later.
- What happened: `C:\Program Files\RADLINK\update\update.log`.
- To turn it off, clear the option in the installer, or run `Disable-ScheduledTask 'RADLINK Update'`. The next installer run by hand sets the task again.

**For the owner.** `packaging/windows/new-update-key.sh <backup file>` makes the signing key once, stores the private half as a secret that only workflows on `main` can read, and switches releases on. Commit the public half. Keep the backup offline: if the key is lost, every user must reinstall by hand.

Whoever can merge to `main` can change software that runs with full rights on every computer with RADLINK. Protect the GitHub account with two-factor authentication and `main` with required checks. `gh variable set AUTO_RELEASE --body off` stops shipping at once. A bad release is fixed by merging a repair; installed copies do not go back to an older number.

Not verified: soundcard access from the service account. Windows may block it; check *Settings > Privacy > Microphone > Let desktop apps access your microphone* first.
