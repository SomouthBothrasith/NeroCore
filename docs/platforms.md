# Platform support

Linux is the tested platform. The Windows and macOS versions are experimental. GitHub builds them and runs the automatic tests on its Windows and macOS machines, but nobody has used the window, the tray icon or the warnings on a real computer there. A cross-target check from Linux compiles only Rust metadata. It does not link the programs or show that they work on a release of the system.

| Platform | Architecture | Evidence |
| --- | --- | --- |
| Arch Linux, kernel 7.3 | x86_64 | Native tests, including real RAM and process reads |
| Other Linux distributions | x86_64 | Release archive and packages tested in containers, and packages on [desktops in virtual machines](#tested-desktops) |
| Windows 10 | x86_64 | MSVC target checked from Linux. Native runtime unverified |
| Windows 11 | x86_64 | Same MSVC target. Native runtime unverified |
| macOS | arm64 | Darwin target checked from Linux. Native runtime unverified |
| macOS | x86_64 | Darwin target checked from Linux. Native runtime unverified |

Other OS and architecture combinations are unverified.

## Tested Linux systems

The release archive needs glibc 2.35 or newer. It was tested in clean containers of these systems, which share the kernel of the Arch Linux test computer.

| System | glibc | Result |
| --- | --- | --- |
| Ubuntu 22.04 LTS | 2.35 | All tests passed |
| Debian 13 | 2.41 | All tests passed |
| Ubuntu 26.04 LTS | 2.43 | All tests passed |
| Fedora 45 | 2.44 | All tests passed |

The tests start all four programs, install the archive, run `status`, `memory`, `apps` and `doctor` against a daemon, restart it, open the dashboard and remove everything again. They use temporary folders, no network, a virtual X display and software rendering. Run them with [test-archive.sh](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/test-archive.sh).

The `.deb` package was tested on the Ubuntu and Debian systems, and the `.rpm` package on Fedora. The package manager installs the package with its dependencies. Then a normal user runs the programs, a package with a higher version replaces it while the daemon and the dashboard run, and the package is removed. Only user files may be left. lintian and rpmlint also run on Debian and Fedora. Run these tests with [test-packages.sh](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/test-packages.sh).

On Debian 13 the package was also tested once in a container with a systemd user session. `nerocore daemon start` used the service in `/usr/lib/systemd/user`, also after an update.

On Ubuntu 22.04 the dashboard was also opened once in Weston, a Wayland compositor. The containers have no notification service, tray host or graphics card, and apart from that one test no systemd user session. Warnings, the tray icon, the freeze guard and the kernels of three of these systems were tested in the virtual machines [below](#tested-desktops). On Ubuntu 22.04 they were not.

### Tested desktops

These tests followed the [testing checklist](testing-checklist.md) with development builds of the packages after 0.2.0. Every one of them ran in a virtual machine (KVM) with 4 CPUs, 4 GB of RAM, a screen of 1280 × 800 and software rendering. **No row is a real computer.** Step 9, a few normal days, does not apply to them, and the explanations in step 3 were opened on Fedora only. Reports from real computers are welcome.

| System | Desktop | Session | systemd | Where, when | Result |
| --- | --- | --- | --- | --- | --- |
| Ubuntu 26.04.1 LTS | GNOME 50.1 | Wayland | 259 | VM, 2026-12-22 and 23 | All steps passed, also the update from the published 0.2.0 archive and removal |
| Fedora 45 | KDE Plasma 6.8.4 | Wayland | 262 | VM, 2026-12-23 | All steps passed, also an update and removal |
| Debian 13.8 | GNOME 48.7 | Wayland | 257 | VM, 2026-12-23 | All steps passed, but no tray icon, because GNOME has no place for it there. Update untested |
| Debian 13.8 | GNOME 48.7 | X11 | 257 | VM, 2026-12-23 | Window, message, start at login and freeze guard work. No tray icon, as above. Hotkey and update untested |
| Fedora 45 | GNOME | | | | Untested |
| Ubuntu, Debian | KDE Plasma | | | | Untested |
| Any | Cinnamon, Xfce, MATE and others | | | | Untested |

What differs between the desktops:

| | Ubuntu, GNOME | Fedora, KDE Plasma | Debian, GNOME |
| --- | --- | --- | --- |
| Tray icon | Yes, with the extension that Ubuntu includes | Yes | No. It needs the extension `gnome-shell-extension-appindicator`, which was not tested |
| Tray icon after login | Yes | Yes | No, as above |
| Desktop messages | Yes | Yes, but Plasma does not keep them in its list after they disappear | Yes |
| Apps from the menu run in | Scopes. Files, Text Editor and the window of Terminal (Ptyxis) in `dbus.service` | Services, `app-ID@RANDOM.service`. Konsole in a scope with groups inside | Scopes. Files in `dbus.service`, GNOME Terminal in a slice of its own |
| [Freeze guard](faq.md#which-of-my-apps-can-the-freeze-guard-end) under real memory pressure | Closed the program that filled the memory | The same, also with several processes, and without ending a protected program in the same service | Closed the program that filled the memory, on Wayland and X11 |
| systemd-oomd | On by default | On by default | Not installed |

### Libraries

The build fails if a program needs a newer glibc or a library that is not listed here.

- All four programs need glibc and `libgcc_s.so.1`.
- `nerocore-daemon` also needs `libdbus-1.so.3`.
- `nerocore-gui` also opens the libraries of the display while it starts, and names the missing ones if it cannot:
  - On X11: libX11, libX11-xcb, libxcb, libXcursor, libXi, libXrender, libxkbcommon and libxkbcommon-x11, and libEGL or libGL.
  - On Wayland: libwayland-client, libwayland-egl, libxkbcommon and libEGL.

[test.Dockerfile](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/container/test.Dockerfile) has the package names for Ubuntu, Debian and Fedora. The packages require the libraries of the first two points. They recommend those of the dashboard, which package managers also install by default, so that the daemon and the command line fit on a system without a desktop.

### Kernel features

NeroCore checks for these features while it runs. Without one, it still runs and does less.

| Feature | Linux | Without it |
| --- | --- | --- |
| Memory stall figures (PSI) | 4.20, if enabled | Pressure relies on RAM, swap and fault counters with lower confidence |
| Memory stall events for normal users | 6.4 | Readings follow the normal interval only. `nerocore doctor` shows `Native pressure events  false` |
| cgroup v2 with systemd user units | | Memory per app is an estimate. The freeze guard and budgets explain why they cannot act |
| `cgroup.kill` | 5.14 | The freeze guard kills the checked processes of an app one by one |
| `process_mrelease` | 5.15 | Memory of a killed app is freed when the kernel gets to it |
| Newer figures in `/proc/meminfo` | varies | `nerocore memory` names each missing figure and counts its memory under Other |

## Capability matrix

The Linux column describes the tested implementation. The Windows and macOS columns describe implementations that are built and tested only automatically. “Unavailable” means the adapter deliberately supplies no value or action.

| Capability | Linux | Windows 10 and 11 | macOS |
| --- | --- | --- | --- |
| Physical memory | /proc/meminfo total and available | GetPerformanceInfo physical total and available pages | hw.memsize and an availability estimate from free plus inactive pages |
| Commit | Committed_AS and CommitLimit, forecast only with strict accounting | CommitTotal and CommitLimit, forecast enabled | Unavailable |
| Paging and compression | Swap occupancy, vmstat transfers, zswap and zram where exposed | EnumPageFilesW occupancy summed across paging files. Compression and paging rates unavailable | vm.swapusage, Mach swap-in and swap-out counters, physical compressor footprint |
| Memory breakdown | /proc/meminfo, /proc/zoneinfo, zram and tmpfs mounts | Unavailable | Unavailable |
| Memory per app | cgroup v2 figures of systemd user units, otherwise an estimate by program path | Estimate by program path | Estimate by program path |
| Native pressure | Optional PSI trigger and cumulative stalls | Low-memory resource notification, polled again while signaled | Dispatch memory pressure source retains the latest normal, warning or critical state |
| Process memory | procfs RSS, virtual size and rotating private measurements | Working set and private commit from GetProcessMemoryInfo. Virtual size unavailable | libproc resident and virtual size. Private size unavailable |
| Identity and CPU | PID plus /proc start ticks, UID, CPU ticks | Toolhelp PID plus creation FILETIME, SID, kernel and user time | PID plus BSD creation time in microseconds, UID, Mach CPU time |
| IPC | Private Unix sockets and peer credentials | Local named pipes restricted to the account and logon session | Private Unix sockets and getpeereid |
| Budget | Advisory or verified delegated cgroup v2 controls | Advisory or verified existing named Job Object commit cap. No assignment or limit changes | Advisory only |
| Recovery | Cooperative release and eligible opt-in Linux actions | Cooperative release only | Cooperative release only |
| Warnings | Session D-Bus | Windows toast | UserNotifications with an authorized application bundle. Unbundled daemon skips delivery |
| Restart after a crash | systemd user service for an installed copy | Unavailable | Unavailable |
| Freeze guard | Applications in their own systemd user scopes, or app services like those of KDE Plasma 6 | Unavailable | Unavailable |

## Cooperative release

The CLI, dashboard, tray and hotkey use the same daemon checks. A cooperative target must opt in through a rule and implement a same-user endpoint. Linux and macOS use `release-<pid>.sock` under the private runtime directory. Windows uses the pipe role `release-<pid>`. The daemon verifies the peer PID, target lifetime, protection and executable before sending `NeroCore/1 release\n` and expects `ok\n`. Acknowledgement does not guarantee reclamation. Unsupported disruptive actions are disabled in the desktop and rejected by the CLI and backend.

## Cross-target checks

For each of `x86_64-pc-windows-msvc`, `aarch64-apple-darwin` and `x86_64-apple-darwin`, substitute the target for TARGET.

```sh
cargo check --workspace --all-targets --locked --target TARGET
cargo clippy --workspace --all-targets --locked --target TARGET -- -D warnings
```

CI runs the workspace checks on Linux, Windows, Apple Silicon macOS and Intel macOS. Hosted Windows Server results cannot establish desktop Windows 10 or 11 compatibility.

## Outstanding native verification

Contributions with native results are welcome. Use a disposable, non-administrator test account with default automation disabled. Record OS edition, build, architecture, Rust version, command output and differences for each platform. Keep action tests mocked. Use an isolated resource-limited environment for any pressure simulation.

1. Run the locked workspace tests and release build on Windows 10, Windows 11, Apple Silicon macOS and Intel macOS. Compare snapshots and process lifetimes against native observations. Record inaccessible rows and process exits.
2. On both Windows versions, compare working set, private commit, system commit and pagefile usage separately. Exercise another SID and session against the original pipe, verify refusal, reconnect, and compare unmanaged, unrelated and read-only managed jobs.
3. On macOS, compare vm_stat, vm.swapusage and process RSS. Exercise pressure transitions, protected processes, foreign socket credentials, sleep and resume. Check that commit stays unavailable and budgets stay advisory.
4. On each desktop, check notification permission granted and denied, restart while the dashboard is open, tray or menu bar updates, hotkey conflict and removal, login enable and removal, and persistence in the expected user directories. Verify that closing the desktop leaves monitoring active.
