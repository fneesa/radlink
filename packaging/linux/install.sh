#!/bin/sh
# Installs or updates the RADLINK gateway as a systemd service. Run as root from the unpacked archive.
# Existing configuration, credentials and audit logs are never changed. The service is not started.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
[ "$(id -u)" = 0 ] || { echo "run this as root" >&2; exit 1; }

if ldd "$here/radlink-gateway" | grep -q 'libasound.so.2 => not found' && command -v apt-get >/dev/null; then
    apt-get update -qq || true
    # Debian 13 and Ubuntu 24.04 renamed the package.
    apt-get install -y libasound2t64 || apt-get install -y libasound2 || true
fi
if ldd "$here/radlink-gateway" | grep 'not found' >&2; then
    echo "install the libraries above first; nothing was changed" >&2
    exit 1
fi

getent passwd radlink >/dev/null || useradd --system --user-group --no-create-home --shell /usr/sbin/nologin radlink
# For a PTT through a USB serial adapter. The name of the group depends on the distribution.
for g in dialout uucp; do
    if getent group "$g" >/dev/null; then
        usermod -aG "$g" radlink
        break
    fi
done
install -d -m 0750 -o root -g radlink /etc/radlink
if [ -e /usr/local/bin/radlink-gateway ]; then
    cp -p /usr/local/bin/radlink-gateway /usr/local/bin/radlink-gateway.previous
fi
install -m 0755 "$here/radlink-gateway" /usr/local/bin/radlink-gateway.new
mv /usr/local/bin/radlink-gateway.new /usr/local/bin/radlink-gateway
install -m 0644 "$here/radlink-gateway.service" /etc/systemd/system/radlink-gateway.service
install -m 0644 "$here/radlink-central.service" /etc/systemd/system/radlink-central.service
if [ ! -e /etc/radlink/gateway.toml ]; then
    install -m 0640 -o root -g radlink "$here/gateway.example.toml" /etc/radlink/gateway.toml
fi
if [ ! -e /etc/radlink/gateway.env ]; then
    umask 077
    printf 'RADLINK_ADMIN_TOKEN=%s\nRADLINK_OPERATOR_TOKEN=%s\n' \
        "$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')" \
        "$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')" >/etc/radlink/gateway.env
fi
systemctl daemon-reload
echo "Installed. Next, choose the sound cards and start the gateway:"
echo "  radlink-gateway --setup-audio --config /etc/radlink/gateway.toml"
echo "  systemctl enable --now radlink-gateway"
echo "To let a radio transmit, see docs/gateway/PTT.md at https://github.com/fneesa/radlink"
echo "The generated tokens are in /etc/radlink/gateway.env (readable by root only)."
