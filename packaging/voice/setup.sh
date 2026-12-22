#!/bin/sh
# Prepares the voice server. Run it once, in this folder:
#   ./setup.sh voice.example.org
# It writes config/ and .env, prints the administrator token once, and starts nothing.
set -eu
cd "$(dirname "$0")"
domain=${1:?usage: ./setup.sh <domain name of this server>}
# A different port or a test address: RADLINK_SITE=10.0.2.2:8443 ./setup.sh 10.0.2.2:8443
site=${RADLINK_SITE:-$domain}
case $domain in *[!a-zA-Z0-9.:-]* | *://*) echo "enter only the name, for example voice.example.org" >&2; exit 1 ;; esac
[ ! -e config ] || { echo "config/ exists already; nothing was changed" >&2; exit 1; }
[ -x ./radlink-voice ] || { echo "radlink-voice is missing in this folder" >&2; exit 1; }

random() { od -An -N32 -tx1 /dev/urandom | tr -d ' \n'; }
umask 077
mkdir -p config data
echo "radlink: $(random)" > config/livekit-keys
token=$(random)
hash=$(echo "$token" | ./radlink-voice --hash-token)
echo "admin admin $hash" > config/tokens
sed -e "s|https://voice.example.org|https://$domain|" -e "s|wss://live.example.org|wss://$domain|" \
    -e 's|^remote_access = "disabled" |remote_access = "behind_tls_proxy" |' voice.example.toml > config/voice.toml

# The server does not run as root. If root prepares it, the files get a user of their own.
user=$(id -u):$(id -g)
if [ "$(id -u)" = 0 ]; then
    user=10001:10001
    chown -R "$user" config data
fi
{
    echo "RADLINK_SITE=$site"
    echo "RADLINK_HTTP_PORT=${RADLINK_HTTP_PORT:-80}"
    echo "RADLINK_USER=$user"
} > .env

echo "Ready. Start it with: docker compose up -d --build"
echo
echo "Administrator token for https://$domain (shown only now, keep it safe):"
echo "  $token"
