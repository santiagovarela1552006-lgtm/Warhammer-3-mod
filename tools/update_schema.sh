#!/usr/bin/env bash
# Copies the newest RPFM schema for the game in project.toml into schema/, and records
# which commit of github.com/Frodo45127/rpfm-schemas it came from.
#
#   tools/update_schema.sh            # newest commit
#   tools/update_schema.sh <commit>   # a specific commit, e.g. to match the gaming laptop
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
schema_file="$(sed -n 's/^schema *= *"schema\/\(.*\)".*/\1/p' "$root/project.toml")"
[[ -n "$schema_file" && "$schema_file" != CHANGE_ME* ]] || { echo "set schema = \"schema/schema_<game>.ron\" in project.toml first" >&2; exit 1; }
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
git clone --quiet --filter=blob:none https://github.com/Frodo45127/rpfm-schemas.git "$tmp/s"
if [[ $# -ge 1 ]]; then git -C "$tmp/s" checkout --quiet "$1"; fi
[[ -f "$tmp/s/$schema_file" ]] || { echo "rpfm-schemas has no $schema_file" >&2; exit 1; }
mkdir -p "$root/schema"
cp "$tmp/s/$schema_file" "$root/schema/$schema_file"
git -C "$tmp/s" log -1 --format='commit %H%ndate   %ci%nmsg    %s' -- "$schema_file" > "$root/schema/SCHEMA_SOURCE.txt"
echo "repo   https://github.com/Frodo45127/rpfm-schemas (head $(git -C "$tmp/s" rev-parse --short HEAD))" >> "$root/schema/SCHEMA_SOURCE.txt"
cat "$root/schema/SCHEMA_SOURCE.txt"
