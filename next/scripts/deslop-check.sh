#!/usr/bin/env bash
# Architectural ratchet gate for the next/ workspace using deslop-please 0.1.6.
# Fails on any finding not listed in next/.deslop-please.allow (or if the file is missing).
# CI and the local self-check share this single invocation.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$script_dir/.."

deslop-please --allow .deslop-please.allow
