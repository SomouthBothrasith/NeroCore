# Install, update and remove

## Install on Linux

There are three ways to install NeroCore. Choose one, because [two copies conflict](#use-only-one-copy). All of them contain the same four programs, a desktop entry, a systemd user service and the documentation. Requirements:

- x86_64 Linux with glibc 2.35 or newer, such as Ubuntu 22.04. NeroCore was tested on the [systems listed here](platforms.md#tested-linux-systems). Older distributions must build from source.
- The D-Bus library `libdbus-1.so.3`, which desktop distributions include. The daemon does not start without it.
- A D-Bus session notification service for desktop warnings. Pressure-based recovery is disabled without one.
- OpenGL with a Wayland or X11 session for the dashboard, and [its libraries](platforms.md#libraries). The tray icon needs a StatusNotifierItem host.
- PSI (`/proc/pressure/memory`) for stall evidence. Without it, pressure confidence relies on RAM, swap and fault counters.

### Ubuntu and Debian

```sh
sudo apt install ./nerocore_0.2.0-1_amd64.deb
```

### Fedora

```sh
sudo dnf install ./nerocore-0.2.0-1.x86_64.rpm
```

The package manager also installs the libraries that NeroCore needs. Installing starts and enables nothing and writes no configuration. The dashboard's libraries are recommended packages, so do not turn those off if you want to use it. Each user [starts monitoring](#first-run) for themselves. The manual pages are `man nerocore`, `man nerocore-daemon`, `man nerocore-gui` and `man nerocore-agent`.

To update, install the newer package in the same way. Programs that are already running keep using the old version, because a package cannot restart the programs of each user. Then run this as your own user, without `sudo`:

```sh
nerocore-gui --quit; nerocore daemon restart
```

This also replaces a daemon of an older version. Settings and history are kept.

### Release archive, for one user

The archive needs no root access, network or language runtime. It does not install missing libraries.

```sh
sha256sum -c nerocore-0.2.0-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf nerocore-0.2.0-x86_64-unknown-linux-gnu.tar.gz
cd nerocore-0.2.0-x86_64-unknown-linux-gnu
./install.sh                     # or: PREFIX=/opt/nerocore ./install.sh
```

The installer copies `nerocore`, `nerocore-daemon`, `nerocore-gui` and `nerocore-agent` to `~/.local/bin`, adds a NeroCore entry to the application menu, puts `nerocore.service` in `~/.local/share/systemd/user` and installs the documentation under `~/.local/share/doc/nerocore`. A normal install starts and enables nothing and writes no configuration. To install over an older version, see [Update](#update).

### Use only one copy

A copy from the archive in `~/.local` and a package are separate, but they share your settings and the running daemon. The systemd service in `~/.local` always wins over the one of the package, and `~/.local/bin` often comes first in `PATH`. An old copy there can therefore keep running after you update the package. `nerocore doctor` names a second copy. To change from the archive to a package, [remove the archive copy](#remove) without `--purge` first. Your settings are kept. If **Launch at login** was on, turn it on again.

## First run

The desktop app shows a short [first screen](desktop.md#the-first-screen) that can start monitoring for you. Without a configuration file, NeroCore monitors and warns only. Nothing is closed or paused.

In the terminal:

```sh
nerocore daemon start             # start monitoring for this user
nerocore status                   # one snapshot of memory and pressure
nerocore pressure                 # level, confidence, explanation and forecasts
nerocore config show              # confirm: enabled = false, dry_run = true
nerocore recover --dry-run        # preview recovery. Without rules, no process matches
nerocore-gui                      # optional dashboard
```

`nerocore doctor` shows the configuration path, daemon connectivity and collection health. Monitoring continues when the terminal or dashboard closes. Enable **Launch at login** in the dashboard settings to start NeroCore with the desktop session.

### Restart after a crash

On Linux, `nerocore daemon start`, the dashboard, the tray and **Launch at login** run an installed daemon as the systemd user service `nerocore.service`. If the daemon crashes, systemd starts it again after two seconds. It gives up after five starts within two minutes. A daemon you stop stays stopped. Closing the terminal or launcher that started it does not end it. `nerocore doctor` shows whether the daemon runs as a service, and why not. Logs are in `journalctl --user -u nerocore.service`.

NeroCore starts the daemon directly, without automatic restarts, when:

- systemd's user manager is not running, or it does not find the unit. It looks in `~/.local/share/systemd/user` and `/usr/lib/systemd/user`, but not under a `PREFIX` such as `/opt/nerocore`.
- The unit runs another copy of the daemon, as with a development build.
- `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME` or `XDG_RUNTIME_DIR` is not at its default, or the session bus or `HOME` differs from the user manager's. The service would not see these values.

## Update

An update keeps settings, rules, protected apps, history and incident records. It never turns on automatic recovery, the freeze guard or incident recording. Close the desktop app and the tray, stop monitoring, install the new version and start monitoring again:

```sh
nerocore-gui --quit; nerocore daemon stop
./install.sh                      # in the folder of the new version
nerocore daemon start
```

The installer refuses to replace a version that is running. If the programs were replaced while NeroCore ran, monitoring continues with the old version. The desktop app and the `nerocore` commands that need the daemon then say "NeroCore was updated. Restart monitoring to finish." Select **Restart monitoring**, or run `nerocore-gui --quit; nerocore daemon restart`. Both ask first. An old desktop app that is still open cannot show this message. It says "Daemon unavailable" until you close it with `nerocore-gui --quit` and open it again.

If the restart fails, run `systemctl --user stop nerocore.service` and then `nerocore daemon start`, or log out and in again.

### Go back to an older version

Install the older version in the same way. It reads the settings file as long as no setting in it is new. The only setting that 0.2.0 and older versions do not know is the one for [incident records](history.md#incident-records), which is in the file only while it is on. **Turn off incident recording in the desktop app before you go back**, and run `nerocore incidents delete` if you do not want to keep the records. An older version neither reads nor deletes them.

If you went back with recording on, `nerocore doctor` says "unknown field `incidents`". The old version then changes nothing in the file, but it runs with safe defaults: monitoring and warnings are on, automatic recovery and the freeze guard are off, and **your rules, protected apps and history limits do not apply**. With the default limits it deletes history that is older than 7 days or above 50 MB. If you keep more than that, first copy `~/.local/state/nerocore/history`. To repair the file, delete these two lines from `~/.config/nerocore/config.toml` and run `nerocore daemon restart`:

```toml
[incidents]
enabled = true
```

Older versions skip events in the history that they do not know and keep them in the file.

## Remove

A package cannot stop the programs of each user or change home folders. Stop NeroCore first, then remove the package with one of the last two commands:

```sh
nerocore-gui --quit; nerocore daemon stop
sudo apt remove nerocore         # Ubuntu and Debian
sudo dnf remove nerocore         # Fedora
```

If monitoring still runs after that, stop it with `systemctl --user stop nerocore.service`. The settings, history, incident records and logs of every user are kept, also with `apt purge`. To delete yours and the login entry:

```sh
rm -rf ~/.config/nerocore ~/.local/state/nerocore ~/.cache/nerocore
rm -f ~/.config/autostart/org.nerocore.NeroCore.desktop
```

A copy from the release archive has its own uninstaller:

```sh
~/.local/share/nerocore/uninstall.sh            # keep settings, history, incident records and logs
~/.local/share/nerocore/uninstall.sh --purge    # also delete them
```

The uninstaller closes the dashboard and tray, stops the daemon and removes the login entry if it points to this installation. Then it removes every installed file, including the service. A graphics driver may keep a shader cache, such as `~/.cache/mesa_shader_cache`, that other programs share. It is left in place.

## Build from source on Linux

Install [stable Rust](https://rustup.rs/), a native linker, pkg-config and D-Bus development files (Arch packages `base-devel` and `dbus`, Debian packages `build-essential`, `pkg-config` and `libdbus-1-dev`, or Fedora packages `gcc`, `pkgconf-pkg-config` and `dbus-devel`). The isolated notification test also requires `dbus-daemon`. If rustup was installed without updating PATH, run `. "$HOME/.cargo/env"` in your shell. Build the binaries and keep them in the same directory.

```sh
cargo build --workspace --release --locked
./target/release/nerocore daemon start
./target/release/nerocore status
./target/release/nerocore pressure
./target/release/nerocore memory
./target/release/nerocore apps
./target/release/nerocore history
./target/release/nerocore top --limit 10
./target/release/nerocore doctor
./target/release/nerocore monitor
```

Ctrl+C closes the monitor while the daemon continues. Run `./target/release/nerocore daemon stop` to stop monitoring. Stop and restart prompt for confirmation. Use `--yes` to confirm in a script. To run in the foreground, start `./target/release/nerocore-daemon` directly.

To build an archive for your own system, run `packaging/linux/build.sh`. The programs in it may not start on older distributions. Release archives come from `packaging/linux/build-container.sh`, which needs Docker and runs the same script on Ubuntu 22.04. `packaging/linux/build-packages.sh` makes the `.deb` and `.rpm` packages [from an archive](../CONTRIBUTING.md#releases). The first two scripts write `dist/nerocore-VERSION-TARGET.tar.gz`, a checksum file and BUILDINFO with the toolchain and input hashes. A rebuild with the same source, Cargo.lock, toolchain, build system and `SOURCE_DATE_EPOCH` produces the same archive.

## Experimental Windows and macOS builds

Install stable Rust and the tools for your system. On Windows these are the [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with "Desktop development with C++", on macOS the command line tools (`xcode-select --install`). GitHub builds NeroCore and runs its tests on both systems for every change, but nobody has used the app on a real computer there yet. Run `cargo build --workspace --release --locked`. Keep the binaries together under `target/release`. Run `nerocore daemon start`, `nerocore doctor` and `nerocore-gui` from that directory using the local executable paths. Windows uses the .exe suffix. Use `nerocore daemon stop` to stop monitoring.

Both adapters support cooperative release only. Windows reads existing named Job Object limits. macOS budgets are advisory, and the standalone daemon needs an authorized application bundle for desktop warnings. A failed warning prevents automatic recovery. The Linux configuration paths, systemd scope controls and X11 shortcuts below apply to Linux.
