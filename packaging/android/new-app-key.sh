#!/bin/sh
# Makes the key that signs the Android app and gives it to the release workflow. The owner runs this
# once, from the repository root, with `gh` logged in and a JDK installed. Until then, releases have
# no app. Android installs an update only if it is signed with the same key: if it is lost,
# everybody has to remove the app, install it again and join again.
set -eu
backup=${1:?usage: new-app-key.sh <file for the backup of the key>}
[ ! -e "$backup" ] && [ ! -e "$backup.password" ] || { echo "$backup exists" >&2; exit 1; }
if gh secret list --env release | grep -q '^RADLINK_APP_KEY'; then
    echo "There is a key already. Phones with the app accept only that one." >&2
    exit 1
fi
umask 077
password=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
printf '%s' "$password" > "$backup.password"
keytool -genkeypair -storetype PKCS12 -keystore "$backup" -storepass:file "$backup.password" -alias radlink \
    -keyalg RSA -keysize 4096 -validity 18250 -dname "CN=RADLINK"
base64 < "$backup" | tr -d '\n' | gh secret set RADLINK_APP_KEY --env release
printf '%s' "$password" | gh secret set RADLINK_APP_KEY_PASSWORD --env release
echo "Done. Move $backup and $backup.password to a safe place offline."
