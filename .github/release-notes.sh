#!/usr/bin/env bash
# Write only available translations. Empty output leaves fallback to the caller.
set -euo pipefail
base="docs/releases/${1:?release tag required}"
en="$base.en.md"
ru="$base.md" # Original Russian URLs are also used by older releases.

if [[ -f "$en" ]] && grep -q '[^[:space:]]' "$en"; then
  cat "$en"
  if [[ -f "$ru" ]] && grep -q '[^[:space:]]' "$ru"; then
    printf '\n\n---\n\n'
    cat "$ru"
  fi
elif [[ -f "$ru" ]] && grep -q '[^[:space:]]' "$ru"; then
  cat "$ru"
fi
