#!/bin/sh
# Makes the key that signs automatic updates and switches releases on. The owner runs this once,
# from the repository root, with `gh` logged in; then commit crates/radlink-updater/update-key.pub.
set -eu
pub=crates/radlink-updater/update-key.pub
backup=${1:?usage: new-update-key.sh <file for the backup of the private key>}
[ ! -s "$pub" ] || { echo "$pub exists. Installed copies trust only that key; a new one cuts them off." >&2; exit 1; }
[ ! -e "$backup" ] || { echo "$backup exists" >&2; exit 1; }
umask 077
cargo run -q -p radlink-updater -- --new-key > "$backup"

# Only workflows on main can read the key.
printf '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}' |
    gh api -X PUT 'repos/{owner}/{repo}/environments/release' --input - >/dev/null
gh api -X POST 'repos/{owner}/{repo}/environments/release/deployment-branch-policies' -f name=main >/dev/null
sed -n 's/^private //p' "$backup" | tr -d '\n' | gh secret set RADLINK_UPDATE_KEY --env release
gh variable set AUTO_RELEASE --body on
umask 022
sed -n 's/^public //p' "$backup" > "$pub"
echo "Done. Move $backup to a safe place offline: without it, a lost secret means that every user must reinstall by hand."
