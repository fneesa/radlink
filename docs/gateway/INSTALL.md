# Installing the Gateway

RADLINK runs directly on a computer or on Proxmox. The programs are the same; only the way the sound card reaches them differs.

| Where | Use it when | Sound card |
|---|---|---|
| **Windows 10/11 or Server, 64-bit** | A normal PC does the job | Internal or USB, nothing to prepare |
| **Debian 12+ / Ubuntu 24.04+** | A dedicated Linux PC | Internal or USB, nothing to prepare |
| **Proxmox: virtual machine** | USB sound cards, or Windows on Proxmox | Pass the USB port or the PCI card to the VM |
| **Proxmox: container** | The host's internal card, little memory | Shared from the host by `create-container.sh` |

Which one was tested how is listed [at the end](#what-has-been-tested).

## Sound cards

Any card that Windows or ALSA offers works: internal, USB, PCI, one or several, also of the same model. HDMI and S/PDIF outputs are never chosen by themselves.

```bash
radlink-gateway --list-audio      # what is there, and how to refer to it
radlink-gateway --setup-audio --config /etc/radlink/gateway.toml
```

`--setup-audio` listens to all inputs while a radio receives something, suggests the loudest one and saves your choice. On Windows, open PowerShell as administrator:

```powershell
Stop-Service RadlinkGateway
& "C:\Program Files\RADLINK\radlink-gateway.exe" --setup-audio --data-dir C:\ProgramData\RADLINK
Start-Service RadlinkGateway
```

| Situation | What to do |
|---|---|
| One radio, one real sound card | Nothing. `auto = true` finds it. The example has two radios, so remove the one you do not have, and its `[[bridges]]` |
| Two radios, two cards | `--setup-audio` |
| Two radios, one stereo card (for example only the internal one) | `--setup-audio`, answer `1l` for the first radio and `1r` for the second. Needs a cable that puts one radio on each side. A mono microphone socket cannot be split and is refused |
| Input and output on different cards | `--setup-audio` asks for them separately |
| Two equal USB cards | They are told apart by the USB port on Linux and by the endpoint on Windows, so keep each one in its port |

The gateway never guesses. If it is not certain which card belongs to which radio, it says so in the dashboard and that radio stays silent, because the wrong card could key the other radio.

To let a radio transmit, continue with [Keying a radio](PTT.md) when the sound works.

## Linux

```bash
tar xzf radlink-linux-x86_64.tar.gz
sudo ./radlink-linux-x86_64/install.sh
sudo radlink-gateway --setup-audio --config /etc/radlink/gateway.toml
sudo systemctl enable --now radlink-gateway
```

This installs ALSA's library if it is missing. It also works on a Proxmox host itself, but a VM or container keeps the host clean. Daily work is described in [Operations](OPERATIONS.md).

## Windows

Run `radlink-setup-x64.exe`; see [Operations](OPERATIONS.md#windows).

## Proxmox: virtual machine

Create a Debian or Windows VM as usual, then pass the sound card through on the Proxmox host. The VM's own emulated sound card is no use: nothing can be plugged into it, so RADLINK ignores it unless you name it.

**USB card**, by port, so that equal cards stay apart and survive replugging:

```bash
lsusb -t                              # find bus and port
qm set <vmid> --usb0 host=1-2         # first radio
qm set <vmid> --usb1 host=1-3         # second radio
```

**Internal card**: this needs IOMMU (VT-d or AMD-Vi) in the firmware, and the host loses the card. Devices in the same IOMMU group go with it.

```bash
lspci -nn | grep -i audio
qm set <vmid> --hostpci0 00:1f.3      # q35 machines: add ,pcie=1
```

If the board does not separate the card from other devices, use a container instead. Then install inside the VM as described above for Linux or Windows.

## Proxmox: container

For Proxmox VE 8.2 or newer. On the host, as root, with the Linux package:

```bash
tar xzf radlink-linux-x86_64.tar.gz
./radlink-linux-x86_64/create-container.sh radlink-linux-x86_64.tar.gz
```

This creates an unprivileged Debian container, gives it the host's sound cards and nothing else, and installs the gateway. `CTID`, `STORAGE`, `TEMPLATE_STORAGE` and `BRIDGE` can be set as variables.

The cards are fixed when the container starts. After adding, removing or replugging one, check `pct config <ctid>`: a container whose `dev` entry does not exist any more does not start. This is why a VM is better for USB cards.

## Opening the dashboard from another computer

The gateway listens only on its own machine, also in a VM or container, because it has no encryption of its own. Use an SSH tunnel:

```bash
ssh -L 8100:127.0.0.1:8100 user@<gateway>     # then open http://127.0.0.1:8100/
```

For permanent access put a TLS proxy in front; see [Security](SECURITY.md).

## What has been tested

| | Tested |
|---|---|
| Windows | Installer and service on Windows Server 2025 without a sound card. Detection on Windows only with made-up device lists |
| Linux, Proxmox VM | Debian 13 as a KVM guest, the kind of VM Proxmox runs, with four emulated cards: detection, setup, two radios on one stereo card, capture |
| Proxmox container | **Not yet on a real Proxmox host.** The script was checked against the Proxmox VE manual and run with stand-ins for `pct` and `pveam` |
| PTT adapter | An emulated FTDI adapter in the same kind of VM: keying, stopping, crash, unplugging. **Not yet a real one**, and not on Windows |
| Real sound cards, USB or PCI passthrough | **Not yet** |
