# Contributing to NeroCore

Open an issue to discuss larger changes before starting. Keep platform APIs outside core. Use synthetic observations for routine tests and never exhaust host memory or act on real user processes. Document safety invariants for any necessary unsafe code.

Run these checks before submitting changes.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

Update Cargo.lock intentionally when dependencies change. Describe the test environment, results and known limitations in the pull request. Report native platform support only for platforms actually tested.

## Releases

1. Run the five checks above on the host, then `cargo check` and `cargo clippy` with `--target` for `x86_64-pc-windows-msvc`, `aarch64-apple-darwin` and `x86_64-apple-darwin`. CI runs the five checks on Linux, Windows and both macOS architectures.
2. Build twice with separate Cargo target directories. Use the same `SOURCE_DATE_EPOCH` for both builds (the script uses the latest commit time when available). Record the archive checksum and `BUILDINFO`.

   ```sh
   packaging/linux/build.sh target/package-a
   CARGO_TARGET_DIR="$PWD/target/package-rebuild" packaging/linux/build.sh target/package-b
   cmp target/package-a/*.tar.gz target/package-b/*.tar.gz
   ```

3. Test a trusted local archive using Xvfb, Mesa software rendering and unprivileged user and network namespaces. The verifier checks the sibling checksum file, installs into a temporary home, exercises defaults, the service file, dry run, restart and reconnection, then tests removal with and without `--purge`.

   ```sh
   cargo build --release --locked -p nerocore-cli --example linux_package
   timeout 90 unshare --user --map-current-user --net target/release/examples/linux_package target/package-a/*.tar.gz
   ```

4. Measure on a quiet host and record the hardware, OS and load. For write accounting, put `TMPDIR` on a disk-backed filesystem. The desktop checks use Cage and a private D-Bus session. Substitute an accessible render node for the GPU test.

   ```sh
   cargo build --release --locked -p nerocore-platform --example measure
   export TMPDIR="$PWD/target"
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin idle
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin guard
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin desktop /dev/dri/renderD128
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin tray
   ```

5. Update [validation](docs/validation.md), the changelog and the [known limitations](docs/limitations.md). List only platforms you actually tested, with the evidence.
