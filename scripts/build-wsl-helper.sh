#!/usr/bin/env bash
# Build on Linux/WSL using installed Rust, or the optional project-private toolchain.
set -euo pipefail
project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_root"
ax_cargo=cargo
if [[ -x "$project_root/.tools/cargo/bin/cargo" && -d "$project_root/.tools/rustup" ]]; then
  export RUSTUP_HOME="$project_root/.tools/rustup"
  export CARGO_HOME="$project_root/.tools/cargo"
  ax_cargo="$CARGO_HOME/bin/cargo"
fi
# Native C dependencies also need musl headers; no machine-wide installation is performed.
if [[ -x "$project_root/.tools/musl-sysroot/usr/bin/musl-gcc" ]]; then
  export CC_x86_64_unknown_linux_musl="$project_root/.tools/musl-sysroot/usr/bin/musl-gcc"
fi
RUSTFLAGS='-C target-feature=+crt-static' "$ax_cargo" build \
  --manifest-path src-tauri/Cargo.toml --release --locked --no-default-features \
  --features bridge --bin lean-ide-bridge --target x86_64-unknown-linux-musl --target-dir src-tauri/target
mkdir -p src-tauri/resources
install -m 755 src-tauri/target/x86_64-unknown-linux-musl/release/lean-ide-bridge src-tauri/resources/lean-ide-bridge
