# Building AX

The desktop app targets Windows x64. Install Node/npm, Rust with the MSVC toolchain, Visual Studio C++ build tools, Git and WebView2. The preview was built with Node 24.24.0 and Rust 1.100.1; older Rust versions are not verified.

## Dependencies and tests

```sh
npm ci
cargo fetch --manifest-path src-tauri/Cargo.toml --locked
npm run build
npx playwright install chromium
npm run test:ui
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --locked
```

On Linux, Playwright may need its documented browser system dependencies. Some browser tests inspect fetched Tauri plugin sources in Cargo's registry, so fetch Cargo dependencies before running them.

## Linux helper

The desktop bundle embeds a Linux helper for WSL. It is generated, not checked into Git. In a Linux/WSL shell with Rust installed, from this checkout:

```sh
rustup target add x86_64-unknown-linux-musl
# Install musl development tools in your Linux environment (musl-gcc must be available).
bash scripts/build-wsl-helper.sh
```

The script produces `src-tauri/resources/lean-ide-bridge`. When using a separate Linux checkout, copy that file into the Windows checkout at the same relative path. The helper is x86-64 Linux, statically linked. Building it requires the `x86_64-unknown-linux-musl` Rust target and a musl C toolchain (`musl-gcc`). The public helper uses musl, not statically linked glibc. You can also use the matching helper from this project's release assets after verifying its checksum.

## Windows application

After the helper exists and `npm run build` has produced frontend assets, in the Windows checkout:

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --bin lean-ide --locked
npm run tauri -- dev
# Or produce an unsigned installer:
npm run tauri -- build --bundles nsis -- --locked
```

The installer is written beneath `src-tauri/target/release/bundle/nsis/`. No signing credentials are included. `npm run dev` by itself is only a browser preview.

For side-by-side native testing, pass a Tauri config override with a unique application identifier. Never run a test build against a user's normal app-data identity. Native tests and screenshots should use disposable projects and fake CLI accounts unless a human explicitly opts into real provider requests.

## Dependency notices

`THIRD_PARTY_NOTICES.txt` records locked npm/Rust package metadata and available license/notice files. It includes platform/build dependencies, so not every listed package is necessarily shipped. Regenerate it after dependency changes:

```sh
# Use a normal Rust environment that can resolve this project's dependencies.
python scripts/generate-notices.py
```

The generator needs installed npm packages and fetched Cargo sources. It copies no credentials or machine paths into its output. Review missing license-file reports before distributing a release.

## Bundled toolchain notices

The Windows installer and Linux helper include code from Rust standard-library/toolchain components outside Cargo metadata. Their supplied notice document is kept in `third_party/rust-COPYRIGHT-library.html`; the musl notice is `third_party/musl-COPYRIGHT`. Both are bundled with the app and should accompany a standalone helper. These files are notices from the tested toolchain, not a claim that every listed component is present in every target.
