# Gateway Operations

The gateway is still a simulation: it has no physical PTT adapter. This guide covers running the service itself. The Linux package has not been installed on a real machine yet; the Windows installer is tested in CI on Windows Server 2025 only.

The commands below are for Linux. For Windows, see [Windows](#windows).

## Install

Needs a 64-bit x86 system with systemd, glibc 2.36 or newer (Debian 12, Ubuntu 24.04), and `libasound2`.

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
notepad C:\ProgramData\RADLINK\gateway.toml     # set the soundcard selectors
Restart-Service RadlinkGateway
Invoke-WebRequest http://127.0.0.1:8100/readyz -SkipHttpErrorCheck   # PowerShell 7
& "C:\Program Files\RADLINK\radlink-gateway.exe" --verify-audit C:\ProgramData\RADLINK\audit\gateway-audit.jsonl
```

- The service `RadlinkGateway` runs as `NT SERVICE\RadlinkGateway`, not as SYSTEM. It can write only to `audit` and `logs`. After a crash Windows restarts it twice, then leaves it stopped.
- **Update:** run the newer installer. It stops the service, which releases PTT, and keeps configuration, tokens and logs. If the task to start the gateway is cleared, start it yourself afterwards.
- **Back up:** stop the service, copy `C:\ProgramData\RADLINK` to a private place, start it again. **Restore:** copy it back and run `radlink-gateway.exe --install-service --start`, which also sets the permissions again.
- **Uninstall** keeps `C:\ProgramData\RADLINK`.

Not verified: soundcard access from the service account. Windows may block it; check *Settings > Privacy > Microphone > Let desktop apps access your microphone* first.
