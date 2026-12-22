#!/usr/bin/env bash
# Quality gate: rustfmt, clippy (-D warnings), workspace tests, and the desktop UI
# typecheck + production build. Requires `cargo` with the `rustfmt`/`clippy`
# components on PATH (see rust-toolchain.toml) and, for the UI part, `npm`.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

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
fi
