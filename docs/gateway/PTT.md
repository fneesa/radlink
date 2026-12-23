# Keying a Radio (PTT)

The gateway can switch the PTT of a radio through a USB serial adapter. Together with a [voice group](VOICE.md), the radio then also transmits what the group says. Without the settings below, PTT stays a simulation and nothing is transmitted.

> **Not tested with a real adapter or radio.** The software was tested with an emulated FTDI adapter in a virtual machine. The connector of the SCOM FC10 PRO is `UNVERIFIED`: no pinout is published, so do not buy or solder a cable before it was measured. Please send a [test record](HARDWARE-VERIFICATION.md#7-test-record-template).

## You need

- **An adapter with a sound card and a PTT switch** for your radio, for example a Digirig Mobile or an AIOC. A bare USB serial cable is not enough: its RTS and DTR pins must not go to a radio directly.
- **A cable that fits the radio.** Kenwood plugs (K1) are common, but not universal.
- **A dummy load** and the lowest power for the first test. Use a frequency that you may transmit on.
- **A time limit in the radio itself** (TOT), if it has one. If the computer freezes, no software can release the PTT.
- **VOX off** in the radio, otherwise any sound of the computer transmits.

## Set up

1. Plug in the adapter and look up its name:

   ```bash
   radlink-gateway --list-serial
   ```

2. Add this to `gateway.toml`, directly below the settings of the radio:

   ```toml
   [radios.ptt]
   kind = "serial"
   port = "/dev/serial/by-id/usb-..."   # Windows: "COM3"
   line = "rts"                         # or "dtr"
   ```

   | Adapter | `line` |
   |---|---|
   | Digirig Mobile | `rts` |
   | AIOC | `dtr` |
   | Others | See the manual. The wrong line does nothing, or transmits all the time |

3. Test it with the gateway stopped. This transmits for one second, after you have typed a word:

   ```bash
   sudo systemctl stop radlink-gateway
   sudo radlink-gateway --test-ptt 1 --config /etc/radlink/gateway.toml \
        --audit-file /var/lib/radlink/audit/gateway-audit.jsonl
   sudo systemctl start radlink-gateway
   ```

   On Windows, as administrator: `Stop-Service RadlinkGateway`, then `& "C:\Program Files\RADLINK\radlink-gateway.exe" --test-ptt 1 --data-dir C:\ProgramData\RADLINK`, then `Start-Service RadlinkGateway`.

4. Set `transmit = true` for the radio in `[[voice.radios]]` of `gateway.toml`, and `allowed_server`, see [Settings](VOICE.md#settings), and restart the gateway. The group is now heard on the air whenever somebody in it speaks.
5. Adjust the output level of the sound card (`alsamixer` on Linux) until the voice is clear and not distorted in another radio. Start low.

| Setting | Meaning |
|---|---|
| `port` | A name that stays with the adapter. `/dev/ttyUSB0` is refused, because it can be another adapter, and so another radio, after the next start |
| `line` | The line that switches the PTT. There is no default |
| `lead_ms` | Time between the PTT and the first sound, `200` by default. Increase it, up to `1000`, if the first syllable is missing |

## How it behaves

- The PTT is released when the gateway stops or crashes, when the adapter or the sound card is unplugged, at `max_tx_secs`, and by the emergency release.
- If the adapter disappears during a transmission, the other radios stay locked until it is back and the release is confirmed. It has no power without USB, so its PTT should be off, but only you can see that.
- Without a running sound output the radio is not keyed: a silent carrier only blocks the channel.
- The **TX** button of the dashboard really transmits, without sound. It asks first.
- Two radios need two adapters. They still transmit one at a time.

## Known limits

- **Linux switches both lines on for a moment whenever a serial port is opened.** The gateway switches them off at once and keeps the port open, so this can happen when the gateway starts and when the adapter is plugged in.
- **Other programs can do the same.** ModemManager, which desktop systems have, tries out serial ports: remove it from a gateway computer (`sudo apt purge modemmanager`).
- After a start the gateway waits about four seconds until the sound cards are stable. Somebody who begins to speak in that time is transmitted only when they press the button again.
- In a Proxmox container the adapter has no lasting name. Use a virtual machine and pass the USB device through; an adapter with a sound card appears as two devices.
- Buttons, squelch and channel of the radio are not controlled.

| Symptom | Reason |
|---|---|
| `No such file or directory` on the dashboard | The adapter is not plugged in, or `port` is wrong |
| `Permission denied` | The service is not in the group of the port (`dialout`): run `install.sh` again |
| `Device or resource busy` | Another program uses the port |
| The PTT works, but nothing is heard | Output level, or the wrong sound card: `--setup-audio` |
