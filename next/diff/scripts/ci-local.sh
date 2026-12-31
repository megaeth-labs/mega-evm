#!/bin/bash
# Runs the check job of `.github/workflows/next.yml` from `next/`.
#
# Usage: ci-local.sh
#   The workflow calls this script, so the commands below are the job.
#   CARGO_TARGET_DIR, when set, is the cargo target directory; otherwise a new
#   directory under the system temp is used. The first failing command stops the run.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
next=$(cd "$here/../.." && pwd)

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  CARGO_TARGET_DIR=$(mktemp -d "${TMPDIR:-/tmp}/mega-evm2-ci.XXXXXX")
fi
mkdir -p "$CARGO_TARGET_DIR"
case "$CARGO_TARGET_DIR" in
  /*) ;;
  *) CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd) ;;
esac
export CARGO_TARGET_DIR

cd "$next"
echo "CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
rustc --version
rustup target add riscv64imac-unknown-none-elf

run() {
  printf '+ %s\n' "$*"
  "$@"
}

# Fails when evm2 has a C backend in the engine's test build without default features.
no_c_backend() {
  local tree
  tree=$(cargo tree --locked -p mega-evm2 --no-default-features -e features -i evm2)
  if grep -E 'evm2 feature "(secp256k1|blst|c-kzg|gmp|bn254-mcl|p256-aws-lc-rs)"' <<< "$tree"; then
    echo "ci-local.sh: evm2 has a C backend without the engine's default features" >&2
    return 1
  fi
}

# Fails when evm2 or alloy has `std` in the test build that leaves the inspector crate out.
no_std_in_dependencies() {
  local tree
  tree=$(RUSTFLAGS="$no_std_flags" cargo tree --locked -p mega-evm2 --no-default-features --prefix none -f '{p} [{f}]')
  if grep -E '^(evm2|alloy-primitives|alloy-consensus|once_cell) v.*[[,]std[],]' <<< "$tree"; then
    echo "ci-local.sh: a dependency has std in the engine's test build without it" >&2
    return 1
  fi
}

run cargo fmt --all --check
run bash scripts/no-jit-check.sh
run cargo clippy -p mega-evm2 --all-targets --locked -- -D warnings
run cargo clippy -p mega-evm2 --all-targets --features compare --locked -- -D warnings
run cargo clippy -p mega-evm2 --lib --no-default-features --locked -- -D warnings
run cargo clippy -p op-evm2 --all-targets --locked -- -D warnings
run cargo clippy -p mega-evm2-diff --all-targets --locked -- -D warnings
run cargo clippy -p mega-evm2-scenarios --all-targets --locked -- -D warnings
run cargo test --locked -p mega-evm2 -p op-evm2 -p mega-evm2-scenarios
run cargo test --locked -p mega-evm2 --features compare --lib
# The engine on evm2's Rust precompile backends, as a proof program runs it. The development
# dependencies must not turn a C backend back on, or the run would test the default build again.
run no_c_backend
run cargo test --locked -p mega-evm2 --no-default-features
# The same with no `std` in evm2 and alloy either, as a proof program builds them: without the
# inspector crate, which turns it on, so only the unit tests and the recorded precompile answers.
no_std_flags="--cfg mega_evm2_no_inspectors"
run no_std_in_dependencies
run env RUSTFLAGS="$no_std_flags" cargo test --locked -p mega-evm2 --no-default-features --lib --test crypto_backends
run cargo test --locked -p mega-evm2-diff --lib
run cargo test --locked -p mega-evm2-diff --test known_differences
run cargo test --locked -p mega-evm2-diff --test give_back
run cargo test --locked -p mega-evm2-diff --test create2_salt_order
run cargo bench --locked -p mega-evm2-diff --bench engine --no-run
run cargo check --locked -p op-evm2 --target riscv64imac-unknown-none-elf --no-default-features
run cargo check --locked -p mega-evm2 --target riscv64imac-unknown-none-elf --no-default-features
run bash diff/scripts/check-regen-refusal.sh
run bash diff/scripts/gate.sh sample
run bash diff/scripts/inspector-blocks.sh
run bash diff/scripts/controls.sh sample
run bash diff/scripts/faults.sh
