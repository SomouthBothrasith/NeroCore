# Platform support

Linux is the tested platform. The Windows and macOS adapters have passed cross-target checks only. A cross-target check compiles Rust metadata for the application and tests. It does not link the binaries, exercise native APIs or establish compatibility with an OS release.

| Platform | Architecture | Evidence |
| --- | --- | --- |
| Arch Linux, kernel 7.3 | x86_64 | Native tests, including real RAM and process reads |
| Windows 10 | x86_64 | MSVC target checked from Linux. Native runtime unverified |
| Windows 11 | x86_64 | Same MSVC target. Native runtime unverified |
| macOS | arm64 | Darwin target checked from Linux. Native runtime unverified |
| macOS | x86_64 | Darwin target checked from Linux. Native runtime unverified |

Other OS and architecture combinations are unverified.

## Capability matrix

The Linux column describes the tested implementation. The Windows and macOS columns describe **compile-only** implementations. “Unavailable” means the adapter deliberately supplies no value or action.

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
| Freeze guard | Applications in their own systemd user scopes | Unavailable | Unavailable |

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
