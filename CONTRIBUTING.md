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

`cargo test -p nerocore-platform --test replay` runs synthetic traces only. `cargo test -p nerocore-cli --test docs` checks the links in the documentation. Links to files that are not installed with it must be full GitHub addresses.

The pictures in the README may show only made-up apps and numbers, never those of a real computer.

## Releases

1. Run the five checks above on the host, then `cargo check` and `cargo clippy` with `--target` for `x86_64-pc-windows-msvc`, `aarch64-apple-darwin` and `x86_64-apple-darwin`. CI runs the five checks on Linux, Windows and both macOS architectures.
2. Build the release archive twice in the container, with separate Cargo target directories. This needs Docker. The build fails if a program needs a newer glibc than 2.35 or an [unlisted library](docs/platforms.md#libraries). Use the same `SOURCE_DATE_EPOCH` for both builds (the script uses the latest commit time when available). Record the archive checksum and `BUILDINFO`.

   ```sh
   packaging/linux/build-container.sh target/package-a
   CARGO_TARGET_DIR="$PWD/target/container-rebuild" packaging/linux/build-container.sh target/package-b
   cmp target/package-a/*.tar.gz target/package-b/*.tar.gz
   ```

   The [Dockerfile](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/container/Dockerfile) pins the base image, the date of the Ubuntu packages and the Rust version. Update them together.

3. Test the archive on every [listed distribution](docs/platforms.md#tested-linux-systems) with `packaging/linux/test-archive.sh target/package-a/*.tar.gz`. It runs the verifier below in containers without a network. To run the verifier on the host, use Xvfb, Mesa software rendering and unprivileged user and network namespaces. The verifier checks the sibling checksum file, installs into a temporary home, exercises defaults, the service file, dry run, restart and reconnection, then tests removal with and without `--purge`.

   ```sh
   cargo build --release --locked -p nerocore-cli --example linux_package
   timeout 90 unshare --user --map-current-user --net target/release/examples/linux_package target/package-a/*.tar.gz
   ```

   Then test updates from the released archives and going back. This needs no display. It also replaces the programs while the old daemon runs, as a package manager does.

   ```sh
   timeout 300 unshare --user --map-current-user --net target/release/examples/linux_package --upgrade target/package-a/*.tar.gz OLD.tar.gz...
   packaging/linux/test-service.sh target/package-a/*.tar.gz OLD.tar.gz...
   ```

   The second command does the same with the systemd user service, in a container with its own systemd. Never run `--upgrade-service` of the verifier outside of it.

   Add a folder with files of the new version to [`crates/nerocore-daemon/tests/samples`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-daemon/tests/upgrade.rs), without real user data.

4. Make the packages from the tested archives, without compiling again. Both runs must give identical files. Then install, update, remove and lint them on every listed distribution. This needs network access for the package managers.

   ```sh
   for dir in target/package-a target/package-b; do
     packaging/linux/build-container.sh "$dir" packaging/linux/build-packages.sh /out
     sha256sum "$dir"/*.deb "$dir"/*.rpm
   done
   packaging/linux/test-packages.sh target/package-a
   ```

   [nfpm.yaml](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/package/nfpm.yaml) lists the files and dependencies of both formats. A new library in [check-abi.sh](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/check-abi.sh) must be added there too. The manual pages in the archive are written from the `--help` texts, and only packages install them. [lintian-overrides](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/package/lintian-overrides) and [rpmlintrc](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/package/rpmlintrc) explain the accepted messages.

5. Measure on a quiet host and record the hardware, OS and load. For write accounting, put `TMPDIR` on a disk-backed filesystem. The desktop checks use Cage and a private D-Bus session. Substitute an accessible render node for the GPU test.

   ```sh
   cargo build --release --locked -p nerocore-platform --example measure
   export TMPDIR="$PWD/target"
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin idle
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin guard
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin desktop /dev/dri/renderD128
   unshare --user --map-current-user --net target/release/examples/measure target/package-a/nerocore-*/bin tray
   ```

6. Build and test the [AUR packages](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/aur/README.md) in a clean Arch Linux container. After the release is published, `packaging/aur/update.sh VERSION` fills in its version and checksums. A maintainer uploads them by hand.

   ```sh
   packaging/aur/test.sh target/package-a/*.tar.gz
   ```

7. Update [validation](docs/validation.md), the changelog and the [known limitations](docs/limitations.md). List only platforms you actually tested, with the evidence.
