#!/bin/sh
# Print what changed in one version, from its section in the changelog.
set -eu
notes=$(awk -v heading="## $1" '
  /^## / { inside = ($0 == heading); next }
  inside { print }
' "$(dirname "$0")/../CHANGELOG.md")
if [ -z "$(printf %s "$notes" | tr -d '[:space:]')" ]; then
  echo "CHANGELOG.md has no changes under \"## $1\"" >&2
  exit 1
fi
printf '%s\n' "$notes" | sed '/./,$!d'
