# NeroCore

NeroCore watches memory pressure on Linux and warns before the system becomes unresponsive. A per-user daemon explains current pressure, estimates approaching exhaustion and identifies growing processes. A terminal client, a desktop dashboard and a tray icon all control the same daemon. Optional recovery and memory budgets act only on applications you explicitly approve. Automation starts disabled with dry-run enabled, and termination needs separate opt-in.

Version 0.2.0 is a Linux x86_64 release candidate. Windows and macOS integrations are experimental and have passed cross-target checks only. See the [capability matrix and outstanding native checks](docs/platforms.md) and the [known limitations](docs/limitations.md). NeroCore cannot guarantee that a system will never freeze.

## Install on Linux

There are four ways to install NeroCore. Choose one, because [two copies conflict](#use-only-one-copy). All of them contain the same four programs, a desktop entry, a systemd user service and the documentation. Requirements:

- x86_64 Linux with glibc 2.35 or newer, such as Ubuntu 22.04. NeroCore was tested on the [systems listed here](docs/platforms.md#tested-linux-systems). Older distributions must build from source.
- The D-Bus library `libdbus-1.so.3`, which desktop distributions include. The daemon does not start without it.
- A D-Bus session notification service for desktop warnings. Pressure-based recovery is disabled without one.
- OpenGL with a Wayland or X11 session for the dashboard, and [its libraries](docs/platforms.md#libraries). The tray icon needs a StatusNotifierItem host.
- PSI (`/proc/pressure/memory`) for stall evidence. Without it, pressure confidence relies on RAM, swap and fault counters.

### Ubuntu and Debian

```sh
sudo apt install ./nerocore_0.2.0-1_amd64.deb
```

### Fedora

```sh
sudo dnf install ./nerocore-0.2.0-1.x86_64.rpm
```

### Arch Linux

The [AUR](https://wiki.archlinux.org/title/Arch_User_Repository) has `nerocore-bin` with the released programs, and `nerocore`, which compiles them on your computer. Install one of them. To update, run `git pull` in that folder first.

```sh
git clone https://aur.archlinux.org/nerocore-bin.git
cd nerocore-bin && makepkg -si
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

Without a configuration file, NeroCore monitors and warns only. Nothing is closed or paused.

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

Install the older version in the same way. It reads the settings file as long as no setting in it is new. The only setting that 0.2.0 and older versions do not know is the one for [incident records](#incident-records), which is in the file only while it is on. **Turn off incident recording in the desktop app before you go back**, and run `nerocore incidents delete` if you do not want to keep the records. An older version neither reads nor deletes them.

If you went back with recording on, `nerocore doctor` says "unknown field `incidents`". The old version then changes nothing in the file, but it runs with safe defaults: monitoring and warnings are on, automatic recovery and the freeze guard are off, and **your rules, protected apps and history limits do not apply**. With the default limits it deletes history that is older than 7 days or above 50 MB. If you keep more than that, first copy `~/.local/state/nerocore/history`. To repair the file, delete these two lines from `~/.config/nerocore/config.toml` and run `nerocore daemon restart`:

```toml
[incidents]
enabled = true
```

Older versions skip events in the history that they do not know and keep them in the file.

## Remove

A package cannot stop the programs of each user or change home folders. Stop NeroCore first, then remove the package with one of the last three commands:

```sh
nerocore-gui --quit; nerocore daemon stop
sudo apt remove nerocore         # Ubuntu and Debian
sudo dnf remove nerocore         # Fedora
sudo pacman -R nerocore-bin      # Arch Linux, or nerocore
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

Install [stable Rust](https://rustup.rs/), a native linker, pkg-config and D-Bus development files (Arch packages `pkgconf` and `dbus`, or Debian packages `pkg-config` and `libdbus-1-dev`). The isolated notification test also requires `dbus-daemon`. If rustup was installed without updating PATH, run `. "$HOME/.cargo/env"` in your shell. Build the binaries and keep them in the same directory.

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

To build an archive for your own system, run `packaging/linux/build.sh`. The programs in it may not start on older distributions. Release archives come from `packaging/linux/build-container.sh`, which needs Docker and runs the same script on Ubuntu 22.04. `packaging/linux/build-packages.sh` makes the `.deb` and `.rpm` packages [from an archive](CONTRIBUTING.md#releases). The first two scripts write `dist/nerocore-VERSION-TARGET.tar.gz`, a checksum file and BUILDINFO with the toolchain and input hashes. A rebuild with the same source, Cargo.lock, toolchain, build system and `SOURCE_DATE_EPOCH` produces the same archive.

## Commands

| Command | Behavior |
| --- | --- |
| `status`, `monitor` | Read one snapshot or stream system updates. Up to four streams can run at once, including the tray. After a daemon restart, run monitor again. |
| `pressure` | Show the level, confidence, explanation, suggested response, forecasts, fastest growers and largest residents. |
| `memory` | Explain where all RAM is, in groups that add up to the total: apps, file cache, files in RAM, kernel, compressed swap, free and other. Linux only. See the [definitions](docs/architecture.md#memory-breakdown). |
| `history` | Read the latest 256 retained observations and events. Timestamps are Unix seconds. |
| `processes`, `top --limit 10` | Show the latest scan or rank by resident memory. CPU and RSS growth need two scans of the same identity. Growth scores flag candidates for investigation. |
| `run --limit 8G -- COMMAND` | Run a command with a memory limit. See [below](#run-a-big-job-with-a-memory-limit). Linux only. |
| `incidents`, `incidents show ID` | Explain [recorded memory shortages](#incident-records) in local time, with or without a running daemon. `--hide-names` replaces app names with numbers. |
| `incidents delete` | Delete all [incident records](#incident-records), with or without a running daemon. Asks for confirmation. |
| `daemon start`, `daemon stop`, `daemon restart` | Manage the current user's daemon. |
| `config show`, `config validate` | Print effective file settings or validate the local TOML file. |
| `doctor` | Show paths, daemon connectivity, whether the daemon runs as a service, native event support, collection health, a second installed copy and other out-of-memory killers. |

Use `--json` for structured output, including `nerocore --json processes`. Monitor writes one JSON object per line. Sizes are bytes, CPU values are basis points and missing measurements carry a reason. Exit codes are 0 for success, 1 for operational or validation failure, 2 for argument errors, 3 for unavailable or lost live connections and 4 for declined confirmation. `run` returns the exit code of its command instead.

### Run a big job with a memory limit

```sh
nerocore run --limit 8G -- make -j12
nerocore run --limit 4G --name rust -- cargo build --release
```

The job cannot use more than the limit, so it cannot fill the RAM alone. 1G is 1024M. If it reaches the limit, Linux ends a process in it and systemd stops the rest, and unsaved work in the job is lost. The job cannot use swap. If the limit cannot be set, the command does not run. The daemon is not needed.

The exit code is that of the command, or 128 plus the signal that ended it. 125 means that NeroCore failed, 126 that the command cannot be run and 127 that it was not found. See [the details](docs/recovery.md#run-a-command-with-a-memory-limit).

## Experimental Windows and macOS builds

On a native host with stable Rust and a platform linker, run `cargo build --workspace --release --locked`. Keep the binaries together under `target/release`. Run `nerocore daemon start`, `nerocore doctor` and `nerocore-gui` from that directory using the local executable paths. Windows uses the .exe suffix. Use `nerocore daemon stop` to stop monitoring.

Both adapters support cooperative release only. Windows reads existing named Job Object limits. macOS budgets are advisory, and the standalone daemon needs an authorized application bundle for desktop warnings. A failed warning prevents automatic recovery. The Linux configuration paths, systemd scope controls and X11 shortcuts below apply to Linux.

## Configuration and sampling

The Linux config path is `$XDG_CONFIG_HOME/nerocore/config.toml` or `~/.config/nerocore/config.toml`. No file is required. Use `config show` to review defaults and `config validate` after editing. Restart the daemon to load changes. Invalid input remains on disk and the daemon reports fallback to safe defaults. The desktop Settings page can update preferences through the daemon. Changes made with the rules, protection and automation commands take effect immediately and are saved to the same file. Saving rewrites TOML formatting and comments.

Normal system updates run every two seconds. Process scans run every 15 seconds by default. Native memory stalls can trigger earlier updates. Private memory is expensive to measure, so only a rotating subset of processes receives a private-byte measurement each scan. See the [architecture](docs/architecture.md) for metric definitions, IPC and limits.

## Pressure, notifications and history

An unavailable countdown means the trend or limit does not support a reliable estimate. On Linux, only strict overcommit mode enables commit forecasting. A pressure level alone cannot trigger process control.

Desktop alerts require a running notification service on the session bus. They start at High pressure with sufficient confidence and include up to three process names. Disable notifications to keep this information off the desktop. These settings can be added to a version 1 config.

```toml
version = 1

[growth]
windows_minutes = [1, 5, 15, 30, 60]
minimum_growth_mib = 32

[notifications]
enabled = true
cooldown_seconds = 120

[history]
enabled = true
retention_days = 7
max_storage_mb = 50
```

The daemon writes local event batches under the per-user state directory. The optional history contains timestamps, pressure levels, memory measurements, the number of processes that Linux ended because of memory and, for growth events, process identifiers and scores. Disabling history stops collecting and serving that archive and leaves existing files in place. A separate capped warning audit remains under `logs/audit`. Use `nerocore --json doctor` for paths. See the [pressure algorithm](docs/pressure.md) for thresholds and limitations.

### Incident records

NeroCore can write down what happens during a memory shortage, so that it can be explained later, even after a freeze and a hard reset. This is off by default, because the records contain **the names of your largest and fastest growing apps**. Turn it on in the desktop app, under **Settings** or with **Turn on recording** on the History page, which asks for confirmation, or with `enabled = true` under `[incidents]` in the configuration file.

```sh
nerocore incidents            # every recorded shortage in a few sentences
nerocore incidents show ID    # sizes, times and what was ended
```

A record reads like this: "Memory ran out at 14:32. firefox grew the most: 3.1 GiB in 4 minutes. The PC restarted before memory recovered." Growth shows a likely cause, not proof, and a freeze, a reset and a power cut look the same afterwards. **What happened?** on the History page shows the same with a chart. After a shortage that ended with a restart or a crash, NeroCore sends one notification without app names and shows one card on the Dashboard. **Copy report** makes a text for a bug report and hides app names unless you choose otherwise.

The records stay on this computer in `~/.local/state/nerocore/incidents`, for at most 30 days, 20 records and 5 MiB. They never contain paths, command lines or window titles. Turning the setting off stops recording at once and keeps existing records until they expire. To delete them now:

```sh
nerocore incidents delete
```

See [what is stored](docs/configuration.md#defaults-and-limits) and the [file format](docs/architecture.md#incident-records).

## Policies and recovery

Start with an advisory rule. Use the exact absolute executable shown by `nerocore --json processes`. Replace the example path with your application's path. A path approval also applies to future binaries at that path. Avoid approving shared interpreters, shells or launchers.

```sh
nerocore rules add --name renderer --exe /opt/renderer/bin/renderer --soft-mib 2048 --track-children
nerocore rules list
nerocore processes
nerocore recover --dry-run
nerocore protect /opt/renderer/bin/renderer
nerocore unprotect /opt/renderer/bin/renderer
nerocore automation pause
nerocore automation resume
nerocore audit
nerocore guard show
nerocore guard enable --dry-run
```

Repeat `--exe` to define a group. A rule may have `--hard-mib`, `--no-warn`, `--protected`, or `--disabled-until` with a Unix timestamp. Protection always wins. `unprotect` clears a separate path override and cannot remove protection defined inside a rule. Use the configuration file and restart to edit or remove rules. Child tracking adds same-user descendants to RSS estimates and inherited protection. It never grants permission to act on them.

**Recovery can lose unsaved work.** Review every action and use dry-run before enabling live operations. `rules add --action` accepts repeatable approvals for `release`, `pause`, `close`, `terminate` and `enforce`. Pause and termination require `--disposable`. Pausing can stall work without freeing RAM. Termination can corrupt files. The default settings in a version 1 configuration are shown below.

```toml
[automation]
enabled = false
paused = false
dry_run = true
allow_termination = false
grace_seconds = 15
cooldown_seconds = 60
max_actions = 3
window_seconds = 300
```

Live actions require `enabled = true`, `dry_run = false` and an unpaused daemon. Resuming preserves the other switches. Pressure-based recovery also requires a fresh shortage, an accepted desktop warning, a grace period and an eligible rule. Disabling desktop notifications prevents pressure-based actions. Only confident Emergency pressure and explicit global termination permission can unlock approved termination. Pause or disable leaves monitoring active.

- `recover --dry-run` previews up to 32 matched instances. Use `recover --dry-run --pid PID --action ACTION` for a specific step.
- `recover --pid PID --start-ticks TICKS --action ACTION` previews, asks for confirmation and rechecks the target. Use creation ticks from the scan or preview. Manual requests use the same checks as automatic recovery. With `--yes` the caller accepts the risks without a prompt.
- `budget --pid PID` reports scope eligibility, current limits in bytes and PSI availability. Thresholds stay advisory unless limits are explicitly applied. Enforcement requires a dedicated existing single-process user scope, a rule with `--scope nerocore-NAME.scope --action enforce --accept-limit-risk` and a confirmed `recover` request with `--action enforce`. This separate operation does not require memory pressure. Limits can cause stalls, allocation failures or workload termination. They affect the entire scope until changed or the scope ends. Recheck after any failure because a write can partially succeed.
- `audit` shows the latest 256 recovery events, independent of optional graph history. Dispatch success gives no guarantee that memory was freed. The next sample records observed headroom. See [recovery safety](docs/recovery.md) for Linux eligibility, cooperative requests and audit retention.

The Linux freeze guard is off by default. If you enable it, NeroCore can close or kill an eligible application without asking when memory is nearly exhausted. It can end the whole application if its processes share one scope and program. Unsaved work will be lost. `nerocore guard enable` asks for confirmation. `guard set` changes its thresholds, `guard disable` turns it off and the global pause stops it. It works only on Linux desktops that start each application in its own systemd scope, and `nerocore doctor` explains when it cannot act. Near its threshold the daemon samples up to ten times a second, and the guard keeps its code in RAM within your memory lock limit. In [1 GiB guest tests](docs/validation.md#freeze-guard-under-real-memory-pressure), the protected heartbeat survived but sometimes ran late. Pressure outside the user's application scopes still triggered the kernel's OOM killer. See [recovery safety](docs/recovery.md#freeze-guard).

## Desktop app and tray

```sh
./target/release/nerocore-gui            # open the dashboard
./target/release/nerocore-gui --history  # open History in a new or existing window
./target/release/nerocore-gui --tray     # tray icon and hotkey only, no window
./target/release/nerocore-gui --login    # what "Launch at login" runs
./target/release/nerocore-gui --run-recovery
./target/release/nerocore-gui --quit     # close the dashboard and tray, monitoring continues
```

The dashboard has five pages: Dashboard, Processes, Automation, History and Settings. Ctrl+1 to Ctrl+5 switch pages, F5 refreshes, Tab moves between controls and the arrow keys move the process selection. With **Group by application**, the Right key opens the selected app and the Left key closes it. Every setting is saved by the daemon, which validates it and rejects edits based on outdated settings. Changes that make recovery more likely or more disruptive need confirmation. Monitoring, pressure, warning and history settings apply after a daemon restart. Rules, protection and automation switches apply immediately.

**Where did my RAM go?** on the Dashboard shows the groups of `nerocore memory` as a bar and a list. Click a group, or press Enter on it, for an explanation. Files in RAM also list their largest folders, whose paths can contain your user name. The figures are requested only while the Dashboard is open and the window is not minimized, at most every 5 seconds, or every 15 in low-resource mode. Linux only.

**Group by application** on the Processes page and **Largest apps** on the Dashboard use the totals of `nerocore apps`. App memory counts shared memory once and leaves out file cache, which the details of an app show separately. A `~` marks an estimate, where the memory of all processes is added up. An app is named after its largest program, so the name can change. Its systemd unit is in the details. Actions are offered only for a single process, never for a whole app.

**Open app with limit…**, at the top of every page, opens an installed app that may use only a part of the RAM. Choose the app and set the limit with the slider, which shows how much RAM is available. If the app reaches the limit, Linux may close it and unsaved work may be lost. Some apps, such as Chrome and Flatpak apps, leave the limit when they start. NeroCore checks this and tells you. Linux only. See [the details](docs/recovery.md#open-an-app-with-a-memory-limit).

The tray runs as a separate lightweight process with no window or GPU context. It shows a pressure gauge, a RAM tooltip and a menu: open the dashboard, memory status, pause or resume automation, run the configured recovery, stop or start monitoring and quit the desktop. Resume, recovery and stop sit behind a confirmation submenu. Closing the dashboard window always ends its process and releases the renderer. With **Keep the tray running when this window closes** off, it also ends the tray. Monitoring continues in the daemon either way. The tray needs a StatusNotifierItem host, such as KDE Plasma, waybar or a GNOME AppIndicator extension. Without a host, the desktop still works without it.

On Linux computers with an Intel or AMD GPU and an NVIDIA GPU, the dashboard loads only Mesa's graphics driver when Mesa drives every display, which saves about 40 MiB. It restarts itself once at launch to do this. NVIDIA still loads when it drives a display, when you request it with `DRI_PRIME`, `__NV_PRIME_RENDER_OFFLOAD`, `__GLX_VENDOR_LIBRARY_NAME` or the `__EGL_VENDOR_LIBRARY_*` variables, or when **Load only the display GPU's driver** is off (`gpu_drivers = "all"`). If the window cannot start this way, the dashboard retries with every driver.

The emergency hotkey and the tray's **Run configured recovery** send one request to the daemon. It runs the saved policy immediately and applies every automatic check, including disable, pause, dry run, protection, a confident shortage and the warning grace period. Global hotkeys work on X11 only. On Wayland, bind `nerocore-gui --run-recovery` to a shortcut in your compositor. History exports write CSV or JSON with timestamps, levels, measurements and optional process IDs, and never overwrite an existing file. See [validation](docs/validation.md#resource-use) for desktop memory and CPU measurements.

## Documentation

| Topic | Document |
| --- | --- |
| Architecture, IPC protocol, storage and privacy | [docs/architecture.md](docs/architecture.md) |
| Memory pressure algorithm | [docs/pressure.md](docs/pressure.md) |
| Configuration reference | [docs/configuration.md](docs/configuration.md) |
| Recovery safety | [docs/recovery.md](docs/recovery.md) |
| Platform support | [docs/platforms.md](docs/platforms.md) |
| Measurements and freeze guard tests | [docs/validation.md](docs/validation.md) |
| Known limitations | [docs/limitations.md](docs/limitations.md) |

## Development

Run `cargo test --workspace --locked` for the test suite or `cargo test -p nerocore-platform --test replay` for synthetic traces. See the [contribution guide](CONTRIBUTING.md).

Licensed under [MIT](LICENSE).
