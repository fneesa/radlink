#!/bin/sh
# Creates an unprivileged Debian container on a Proxmox VE 8.2 or newer host, passes the host's sound
# cards through and installs the RADLINK gateway in it. Run as root on the Proxmox host:
#   ./create-container.sh radlink-linux-x86_64.tar.gz
# Defaults can be changed with variables, for example: STORAGE=local-zfs CTID=120 ./create-container.sh ...
# Existing containers and the host's own settings are not touched.
set -eu
tar=${1:?usage: create-container.sh <radlink-linux-x86_64.tar.gz>}
[ -f "$tar" ] || { echo "$tar does not exist" >&2; exit 1; }
[ "$(id -u)" = 0 ] && command -v pct >/dev/null || { echo "run this as root on a Proxmox VE host" >&2; exit 1; }
ls /dev/snd/pcm* >/dev/null 2>&1 || { echo "this host has no sound card, or one is reserved for a VM" >&2; exit 1; }

CTID=${CTID:-$(pvesh get /cluster/nextid)}
STORAGE=${STORAGE:-local-lvm}                    # for the container's disk
TEMPLATE_STORAGE=${TEMPLATE_STORAGE:-local}
BRIDGE=${BRIDGE:-vmbr0}

pveam update >/dev/null
template=$(pveam available --section system | awk '$2 ~ /^debian-1[23]-standard/ {print $2}' | sort -V | tail -1)
[ -n "$template" ] || { echo "no Debian template found" >&2; exit 1; }
pveam list "$TEMPLATE_STORAGE" | grep -q "$template" || pveam download "$TEMPLATE_STORAGE" "$template"

pct create "$CTID" "$TEMPLATE_STORAGE:vztmpl/$template" --hostname radlink --unprivileged 1 --features nesting=1 \
    --cores 1 --memory 512 --swap 256 --rootfs "$STORAGE:4" --net0 "name=eth0,bridge=$BRIDGE,ip=dhcp" --onboot 1
# 29 is the group `audio` in every Debian. The container sees the cards, not the rest of /dev.
n=0
for node in /dev/snd/controlC* /dev/snd/pcmC* /dev/snd/timer; do
    [ -c "$node" ] || continue
    pct set "$CTID" "--dev$n" "$node,gid=29,mode=0660"
    n=$((n + 1))
done
pct start "$CTID"
i=0
until pct exec "$CTID" -- sh -c 'ip route | grep -q default' 2>/dev/null; do
    i=$((i + 1))
    [ $i -lt 60 ] || { echo "container $CTID has no network; fix that, then install the package in it" >&2; exit 1; }
    sleep 1
done
pct push "$CTID" "$tar" /root/radlink.tar.gz
pct exec "$CTID" -- sh -ec 'cd /root && tar xzf radlink.tar.gz && ./radlink-linux-x86_64/install.sh && radlink-gateway --list-audio'
cat <<END

Container $CTID is ready. Choose the sound cards and start the gateway:
  pct exec $CTID -- radlink-gateway --setup-audio --config /etc/radlink/gateway.toml
  pct exec $CTID -- systemctl enable --now radlink-gateway
END
