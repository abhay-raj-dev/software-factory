#!/bin/sh
# Apply the reference egress policy on the factory host.
# Run this on the host, never inside a sandbox command.
# `egress.nft` drops destinations that are not filled in from allowlist.txt
# and logs them with the prefix security_denied.
set -eu
cd "$(dirname "$0")"
if [ "${1:-}" = "--print" ]; then
  cat egress.nft
  exit 0
fi
if ! command -v nft >/dev/null 2>&1; then
  echo "nft is required to apply deploy/dagger/egress.nft" >&2
  exit 1
fi
echo "applying host egress allowlist $(pwd)/egress.nft" >&2
nft -f egress.nft
