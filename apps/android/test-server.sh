#!/bin/sh
# Starts LiveKit and radlink-voice for the tests that run on an emulator. For tests only: the
# secrets are public. Usage: apps/android/test-server.sh [folder]; stop with "kill $(cat <folder>/pid)"
# and "docker rm -f radlink-test-livekit".
set -eu
cd "$(dirname "$0")/../.."
dir=${1:-$(mktemp -d)}
mkdir -p "$dir"
secret=test-secret-test-secret-test-secret-0
docker run -d --rm --name radlink-test-livekit --network host \
  -e "LIVEKIT_KEYS=devkey: $secret" -e "LIVEKIT_CONFIG={token_revocation: {enabled: true}}" \
  livekit/livekit-server:v1.14.1 --dev --bind 127.0.0.1 >/dev/null
cargo build --locked -q -p radlink-voice
bin=target/debug/radlink-voice
umask 077
echo "devkey: $secret" > "$dir/keys"
echo "admin test $(echo admin-token-aaaaaaaaaaaaaaaaaaaaaaaa | $bin --hash-token)" > "$dir/tokens"
# 10.0.2.2 is this computer, seen from an emulator.
sed -e 's|https://voice.example.org|http://10.0.2.2:8300|' -e 's|wss://live.example.org|ws://10.0.2.2:7880|' \
  -e "s|/var/lib/radlink-voice/|$dir/|; s|/etc/radlink-voice/tokens|$dir/tokens|; s|/etc/radlink-voice/livekit-keys|$dir/keys|" \
  configs/voice.example.toml > "$dir/voice.toml"
nohup $bin --config "$dir/voice.toml" > "$dir/log" 2>&1 &
echo $! > "$dir/pid"
i=0
until curl -sf http://127.0.0.1:8300/readyz >/dev/null; do
  i=$((i + 1))
  if [ $i -gt 30 ]; then cat "$dir/log"; exit 1; fi
  sleep 1
done
echo "voice server ready, files in $dir"
