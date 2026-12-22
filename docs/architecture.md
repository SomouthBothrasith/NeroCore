# Architecture

NeroCore is one Cargo workspace with six crates. A per-user daemon owns all monitoring, policy and recovery state. The CLI, dashboard and tray are clients. Closing them never affects monitoring or recovery.

```text
native samplers → daemon scheduler → core analysis → snapshot → local IPC → CLI / dashboard / tray
                                          ↓
                                   recovery proposal
                                          ↓
                           daemon checks current authorization
                                          ↓
                            platform action → fresh sample
```

| Crate | Responsibility |
| --- | --- |
| `nerocore-engine` | Platform-free metric types, configuration, pressure classification, forecasting, growth scoring, rules and the recovery planner. It contains no unsafe code and takes time and observations as inputs, so tests replay them. |
| `nerocore-platform` | Native collectors, process identity, pressure events, capability checks, actions, per-user storage paths and starting the daemon. Linux uses procfs, PSI, pidfds and cgroup v2. Windows and macOS adapters are experimental. |
| `nerocore-daemon` | Scheduling, live state, warnings, history, authorization, recovery execution and the IPC server. |
| `nerocore-ipc` | Versioned messages, bounded framing and the private local transport. |
| `nerocore-cli` | Terminal and JSON views, diagnostics, confirmations and daemon lifecycle. |
| `nerocore-gui` | The egui dashboard, the windowless `nerocore-agent` tray and hotkey executable, preferences and login integration. |

## Starting the daemon

The CLI, dashboard, tray and login entry share one function, [`daemon::start`](../crates/nerocore-platform/src/daemon.rs). It starts the systemd user service [`nerocore.service`](../packaging/linux/nerocore.service) when all of these are true, and the sibling `nerocore-daemon` binary otherwise:

1. `HOME` is set, `XDG_RUNTIME_DIR` is `/run/user/UID` and the other XDG folders are at their defaults. This is checked before any `systemctl` call, so an isolated client or test never contacts the user's real service.
2. The user manager answers, its folders are also at their defaults, and it has the same `HOME` and session bus.
3. The unit is loaded and runs exactly one program, the daemon next to this client.

Windows, macOS and development builds always start the binary directly.

| | Service | Direct start |
| --- | --- | --- |
| Crash or kill | Restarted after 2 seconds, at most 5 starts in 2 minutes | Stays down |
| Requested stop | The daemon exits with 0, so `Restart=on-failure` leaves it stopped | Stays stopped |
| Control group | `app.slice/nerocore.service` | That of the program that started it |
| Startup check in the CLI | The unit's main PID must answer | The child's PID must answer |

A start by the user first clears the start limit, which is only meant for crashes. The unit is not enabled and has no `[Install]` section. **Launch at login** starts it through the login entry. The unit leaves the memory lock limit at the user manager's default, which the freeze guard needs. The guard acts only on `.scope` units, so it never targets the service.

## Daemon threads

The daemon manages up to 13 threads on Linux and 12 elsewhere, including the main thread and excluding any helpers started by native libraries.

| Thread | Work | Bound |
| --- | --- | --- |
| main | Samples system memory, classifies pressure, forecasts and publishes the snapshot | Never blocks on a lock. A busy reader causes one skipped publish. |
| `process-scan` | Scans processes, measures apps, looks for other out-of-memory killers, scores growth, sums budgets | One pending scan request. Up to 4096 rows and 512 apps per batch. |
| `recovery` | Plans and authorizes recovery and dispatches approved actions | Woken immediately on a rise to Critical or Emergency, otherwise once a second. |
| `freeze-guard` | Checks severe shortages independently on Linux | Off by default. When armed, a busy guard plan makes the sampler retry at the fastest interval (100 ms) without waiting for the lock. |
| `desktop-warning` | Delivers desktop warnings | Two queued notices and one in flight. At most one is about kernel kills, so it cannot take the place of a pressure warning. A two-second D-Bus timeout. |
| `history` | Writes the history and audit journals | 64-record queue. Overflow is counted and dropped. |
| `local-ipc` | Accepts client connections | Up to 6 concurrent client threads, including up to 4 subscriptions. |

Disk writes, notification delivery and client I/O never run on the sampling thread. The critical path reuses an 8 KiB read buffer for procfs. Each classification formats two short explanation strings. Collections are bounded: 256 system samples or five minutes, 4096 process rows, 512 apps, 80 points for each of up to 4096 growth series, and 64 planner records.

## Emergency path

Detection, decision and action stay inside the daemon:

1. The sampler publishes a Critical or Emergency assessment and wakes the recovery worker without waiting for its next tick.
2. The worker reads the latest sample. It requires the sample to be fresh, the pressure confident and the warning grace period complete. The warning must have been delivered after the current incident started. A sampling gap longer than twice the normal interval, as after sleep, starts a new incident.
3. The planner selects the next approved step for an eligible process. Policy, protection, cooldowns and the action allowance are checked again just before dispatch.
4. The result is recorded in the recovery audit. Only a later sample reports whether headroom returned.

No GUI, notification service or client connection is needed after the warning was delivered. The release build reaches a decision in about 1 ms after Critical pressure is published (see [validation](validation.md#resource-use)). NeroCore uses no real-time priority. The optional [Linux freeze guard](recovery.md#freeze-guard) can lock a fixed set of code, stack and buffer pages within the user's memory-lock limit. It releases those locks when paused or disabled.

## Local IPC

Each connection carries one request. A subscription streams status until disconnect. The daemon refuses a fifth stream so that subscriptions alone cannot exhaust all six connections. Other simultaneous requests can still fill the remaining slots. Subscribers wait on a condition variable for a new sample sequence or shutdown. They release the state lock before writing to a client. On Unix the listener waits for socket readiness and checks shutdown at least every 250 ms while idle. The Windows named-pipe loop retries every 50 ms when no client is waiting.

| Property | Value |
| --- | --- |
| Transport | Unix socket `daemon.sock` in a private runtime directory on Linux and macOS. Named pipes restricted to the account and logon session on Windows. No network socket. |
| Access | Runtime directory 0700, socket 0600 and peer credential check. Only the same user may connect. |
| Framing | 4-byte big-endian length, then UTF-8 JSON `{"version": 9, "message": …}` |
| Limits | Requests 64 KiB, responses 8 MiB, 2-second socket timeouts, up to 65 seconds for subscription reads. |
| Validation | Unknown versions, unknown fields, duplicate fields, malformed and truncated frames are rejected. |

Requests are `status`, `processes`, `subscribe`, `history`, `memory`, `stop` and `control`. Control operations are `settings`, `list`, `add`, `protect`, `pause`, `preview`, `recover`, `budget`, `audit`, `update` and `run`. Operations that loosen safety (unprotect, resume, action approvals, live recovery and loosening settings) carry `confirmed: true` only after the client has asked the user. The daemon checks every request against its own state. A client cannot bypass disable, pause, dry-run or protection. Recovery requests pin PID, creation time and executable, and the daemon rejects them if any of these changed.

The protocol version changes whenever a message changes. Upgrade the CLI, daemon and desktop together. See [the protocol source](../crates/nerocore-ipc/src/lib.rs) for message fields.

## Memory breakdown

`memory` explains where all RAM is, including memory that no process shows. The daemon measures it in the client's thread when asked, never in the sampler. `nerocore memory` prints it. The arithmetic is in [`breakdown.rs`](../crates/nerocore-engine/src/breakdown.rs), the reading in [`linux/breakdown.rs`](../crates/nerocore-platform/src/linux/breakdown.rs). Windows and macOS answer that it is not available.

Every byte is in exactly one group and the groups add up to `MemTotal`. They have two sides. The groups in use add up to `MemTotal - MemAvailable`, the same as **RAM in use** on the Dashboard and `nerocore status`. The available groups, which are Free, File cache and Kernel that can be freed, add up to `MemAvailable`. Names in the table are fields of `/proc/meminfo` unless noted.

| Group | Definition | Notes |
| --- | --- | --- |
| Apps | `AnonPages` | Includes transparent huge pages. |
| Kept by Linux | Free, file cache and reclaimable kernel memory added up, minus `MemAvailable` | Linux needs part of its cache right now and keeps a small reserve. This part is taken off File cache first, then off the kernel memory that can be freed, then off Free. If `MemAvailable` is higher than those groups, it is zero and the available side adds up to less. |
| File cache, can be freed | `Buffers + Cached - Shmem`, without the part kept by Linux | `Cached` includes `Shmem` but not `Buffers` or `SwapCached`. A small part, such as locked files, cannot be freed at once. |
| Files in RAM and shared memory | `Shmem` | tmpfs files, shared memory between programs and the buffers of some graphics drivers. |
| Kernel, can be freed | `SReclaimable` | See Kept by Linux. |
| Kernel | `SUnreclaim + KernelStack + PageTables + SecPageTables + Percpu` | `SecPageTables` (virtual machines and IOMMU) is not part of `PageTables`. A few MiB of `Percpu` can come from boot memory outside `MemTotal`. |
| Compressed swap | `Zswap` + the third value of each `/sys/block/zram*/mm_stat` | The zram pool is in no `meminfo` field. It includes zram devices that are not used for swap. |
| Free | `MemFree` + pages on per-CPU free lists in `/proc/zoneinfo` | `MemFree` leaves these lists out. They can hold hundreds of MiB for some seconds after memory is freed. |
| Other | `MemTotal` minus all groups above | Memory that drivers and other kernel code take without a field of their own. Graphics drivers often use the most. |

These figures are left in Other on purpose:

- `Hugetlb`, the pool of reserved huge pages. It is in no other field. Only programs that ask for huge pages can use it, so it is neither free nor normal app memory. `huge_pages_bytes` reports it separately.
- `GPUActive` and `GPUReclaim`, on kernels that have them. `graphics_bytes` reports them separately. Zero does not mean that no driver uses memory, because many drivers do not report it.
- `VmallocUsed`. On most kernels it includes `KernelStack`, so adding it would count stacks twice.
- `SwapCached`. Part of it is also in `AnonPages`.
- `KReclaimable` beyond `SReclaimable`.

`meminfo` is not read at one instant, and the other files are read just after it. Memory that moves in between can be counted twice. If the groups exceed `MemTotal`, the excess is taken off Free first, then file cache, reclaimable kernel memory, compressed swap, shared memory, apps and kernel. `excess_bytes` reports it, and Other is zero, never negative. A figure the kernel does not report is listed in `missing` with a reason, and its memory is part of Other. A group with no figures at all has a reason instead of a size. Without `Shmem`, the file cache has no size either.

The answer also lists up to 16 of the largest tmpfs mounts from `/proc/self/mountinfo`. A mount is queried only if its path crosses local file systems and nothing covers it, because a dead network mount can hang the caller. A file system mounted in several places is listed once and empty ones are left out. Mounts that are covered, unsafe to query, without a size limit or inaccessible are counted in `unchecked`. Mounts inside containers and other private mount namespaces are not visible at all. Files in a tmpfs can be partly in swap, so mounts can add up to more than the group. Mount paths can contain user names. They go only to the client that asked and never to history or logs.

## Memory per app

Adding up the resident memory of an app's processes counts the memory they share once for each process. On Linux, a desktop that uses systemd starts each app in its own scope or service, and the kernel counts every page of that unit once. The process scan uses those figures. `nerocore apps` prints them, and the `processes` answer carries them in `apps`. The reading is in [`linux/apps.rs`](../crates/nerocore-platform/src/linux/apps.rs), the grouping in [`apps.rs`](../crates/nerocore-engine/src/apps.rs).

| Figure | Source in the unit's cgroup folder |
| --- | --- |
| App memory, `app_bytes` | `anon + shmem` of `memory.stat` |
| File cache, `cache_bytes` | `file - shmem` of `memory.stat`, because `file` includes `shmem` |
| Swap, `swap_bytes` | `memory.swap.current` |
| Total, `total_bytes` | `memory.current`, which adds file cache and kernel memory. It makes apps look too big, so it is only in the JSON output. |

**Finding apps.** The scan reads `/proc/PID/cgroup` of each process and takes the first `.scope` or `.service` below the user's `app.slice`. Slices in between are followed, because systemd nests them: GNOME Terminal and programs started over D-Bus get a slice of their own, such as `app-NAME.slice/NAME.service`. Groups that an app creates inside its own unit belong to the app. A unit is read once per scan, when its first process is seen, so a unit without processes is not listed. The list holds 512 apps, and `truncated` says when there were more. Which apps are left out does not depend on their size.

**Names.** Units are often named after the launcher. An app opened from fuzzel runs in `app-niri-fuzzel-PID.scope`. NeroCore therefore finds the largest process in the unit and uses the name of the process that first ran the same program. The unit is shown as a detail, written as systemd writes it, with `\x2d` for a hyphen. The name can change between scans when another program becomes the largest. The unit does not change while the app runs.

**Estimates.** Programs outside `app.slice`, such as the compositor, are grouped by installed program path, if the path is readable. That excludes most system services. Their app memory is the added resident memory and is marked with `estimate`. It counts shared memory more than once and includes mapped program files, so it is not comparable with a measured app. A unit without figures, for example without the memory controller, is estimated in the same way. Without cgroup v2, and on Windows and macOS, every app is an estimate and `unavailable` has the reason.

Limits of the measured figures:

- A terminal's unit contains everything started in that terminal, including builds. It is one app here.
- Memory is charged to the unit that touched it first. Shared memory and cached files that several apps use appear in only one of them.
- Memory stays charged to a unit after the process that used it has ended, until it is freed or the unit ends. Files in a tmpfs such as `/tmp` can keep app memory high.
- App memory does not match the [memory breakdown](#memory-breakdown). `anon` is part of Apps there and `shmem` is part of Files in RAM and shared memory. The breakdown also covers the whole system.
- Memory that graphics drivers take for an app may not be charged to it.
- Swap of one process is `VmSwap`, which leaves out shared memory. The swap of a unit includes it.

App and unit names go only to clients of the same user, never to history or logs.

The dashboard and the tray agent each hold a lock file and a private socket (`dashboard.sock`, `agent.sock`) in the same runtime directory. These accept one short text command per connection from the same user, such as `focus`, `page:3` or `quit`.

## Storage and privacy

| Data | Linux location | Notes |
| --- | --- | --- |
| Settings | `$XDG_CONFIG_HOME/nerocore/config.toml` | Optional. Atomic 0600 saves. The daemon never overwrites a file it cannot parse. |
| History | `$XDG_STATE_HOME/nerocore/history/events-<hour>.jsonl` | Optional. 0600 files in a 0700 directory, 7 days and 50 MB by default. |
| Warning and recovery audits | `$XDG_STATE_HOME/nerocore/logs/` | Always on, capped at 256 KiB and 30 days. |
| Runtime sockets and locks | `$XDG_RUNTIME_DIR/nerocore/` | Removed or replaced on restart. |
| Exports | Chosen by the user | 0600, never overwrites an existing file. |

Journals store numeric measurements, levels, process identities (PID plus creation time) and the number of processes that the kernel ended. They never store process names, paths, command lines or environment variables. Desktop warnings include up to three process names unless notifications are disabled. NeroCore sends no telemetry, opens no network connections and needs no network access.
