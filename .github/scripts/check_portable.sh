#!/usr/bin/env bash
# Fails if a release program needs libraries that a plain Linux or macOS doesn't have.
#   check_portable.sh <program>
set -euo pipefail

max_glibc=2.35
program="$1"
fail() { echo "::error::$program $1"; exit 1; }

if [ "$(uname -s)" = Darwin ]; then
  libraries=$(otool -L "$program" | tail -n +2 | awk '{ print $1 }')
  echo "$libraries"
  other=$(grep -vE '^(/usr/lib/|/System/)' <<<"$libraries" || true)
  [ -z "$other" ] || fail "links libraries that macOS doesn't have: $other"
else
  libraries=$(objdump -p "$program" | awk '$1 == "NEEDED" { print $2 }')
  echo "$libraries"
  [ -n "$libraries" ] || fail "has no readable library list"
  other=$(grep -vE '^(libc|libm|libgcc_s|libz|ld-linux-[a-z0-9_-]+)\.so\.[0-9]+$' <<<"$libraries" || true)
  [ -z "$other" ] || fail "links libraries that may be missing: $other"
  glibc=$(objdump -T "$program" | grep -oE 'GLIBC_[0-9.]+' | cut -d_ -f2 | sort -Vu | tail -n 1)
  echo "newest glibc symbol: $glibc"
  [ "$(printf '%s\n' "$glibc" "$max_glibc" | sort -V | tail -n 1)" = "$max_glibc" ] || fail "needs glibc $glibc, newer than $max_glibc"
fi
