#!/bin/bash
# Fails when a lockfile holds an `evm2-jit*` package. The engine runs on evm2's interpreter only:
# compiled code does not apply the gas rules Satin's configuration and type family add, so a JIT
# or AOT crate in the dependency graph must not arrive unnoticed.
#
# Usage: no-jit-check.sh [lockfile]
#   lockfile defaults to `next/Cargo.lock`. Exit status 0 when it holds no such package, 1 when
#   it does (each is printed), 2 when it cannot be read or lists no package at all.
set -euo pipefail

lock=${1:-"$(cd "$(dirname "$0")/.." && pwd)/Cargo.lock"}
if [ ! -r "$lock" ] || ! grep -q '^name = "' "$lock"; then
  echo "no-jit-check.sh: $lock is not a readable lockfile" >&2
  exit 2
fi
if found=$(grep '^name = "evm2-jit' "$lock"); then
  echo "no-jit-check.sh: $lock holds a JIT package:" >&2
  printf '%s\n' "$found" >&2
  exit 1
fi
echo "no-jit-check.sh: no evm2-jit package in $lock"
