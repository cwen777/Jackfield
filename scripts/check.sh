#!/usr/bin/env bash
# Quality gate: the desktop UI production build (required by the Tauri crate at
# compile time), then rustfmt, clippy (-D warnings) and workspace tests, then the
# UI typecheck. Requires `cargo` with the `rustfmt`/`clippy` components on PATH
# (see rust-toolchain.toml) and `npm` for the UI steps.
set -euo pipefail

cd "$(dirname "$0")/.."

# The desktop crate embeds apps/desktop-ui/dist via tauri::generate_context!,
# so the frontend must be built before any cargo step that compiles it.
if command -v npm >/dev/null 2>&1; then
  (
    cd apps/desktop-ui
    if [ ! -d node_modules ]; then
      npm ci
    fi
    npx tsc --noEmit
    npm run build
  )
else
  echo "check: npm not found; skipping apps/desktop-ui typecheck and build" >&2
  if [ ! -d apps/desktop-ui/dist ]; then
    echo "check: apps/desktop-ui/dist is missing; build the UI with npm first" >&2
    exit 1
  fi
fi

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
