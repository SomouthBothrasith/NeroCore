# Architecture

NeroCore is one Cargo workspace with six crates. A per-user daemon owns all monitoring, policy and recovery state. The CLI, dashboard and tray are clients. Closing them never affects monitoring or recovery. The daemon explains the current pressure, estimates when memory will run out and finds growing processes. Optional recovery and memory budgets act only on applications that the user approves. Automation starts disabled with dry run on, and termination needs a separate opt-in.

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

The CLI, dashboard, tray and login entry share one function, [`daemon::start`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-platform/src/daemon.rs). It starts the systemd user service [`nerocore.service`](https://github.com/SomouthBothrasith/NeroCore/blob/main/packaging/linux/nerocore.service) when all of these are true, and the sibling `nerocore-daemon` binary otherwise:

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

A start by the user first clears the start limit, which is only meant for crashes. The unit is not enabled and has no `[Install]` section. **Launch at login** starts it through the login entry. The unit leaves the memory lock limit at the user manager's default, which the freeze guard needs. The guard acts only on `.scope` units and on [services with the name of an opened app](recovery.md#app-services-of-kde-plasma), so it never targets this one.

## Daemon threads

The daemon manages up to 14 threads on Linux and 13 elsewhere, including the main thread and excluding any helpers started by native libraries.

| Thread | Work | Bound |
| --- | --- | --- |
| main | Samples system memory, classifies pressure, forecasts and publishes the snapshot | Never blocks on a lock. A busy reader causes one skipped publish. |
| `process-scan` | Scans processes, measures apps, looks for other out-of-memory killers, scores growth, sums budgets | One pending scan request. Up to 4096 rows and 512 apps per batch. |
| `recovery` | Plans and authorizes recovery and dispatches approved actions | Woken immediately on a rise to Critical or Emergency, otherwise once a second. |
| `freeze-guard` | Checks severe shortages independently on Linux | Off by default. When armed, a busy guard plan makes the sampler retry at the fastest interval (100 ms) without waiting for the lock. |
| `desktop-warning` | Delivers desktop warnings | Three queued notices and one in flight. At most one is about kernel kills and one about an [earlier shortage](#explaining-records), so they cannot take the place of a pressure warning. Waits up to two seconds for a new process scan before it names apps. A two-second D-Bus timeout. The connection stays open after the first message, because GNOME removes the messages of an app that left the bus. |
| `history` | Writes the history and audit journals | 64-record queue. Overflow is counted and dropped. |
| `incidents` | Writes, expires and completes the [incident records](#incident-records) | 64-message queue. Overflow is counted and dropped. Idle while recording is off, except for an hourly check for expired records. |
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
| Framing | 4-byte big-endian length, then UTF-8 JSON `{"version": 9, "message": …}`, the same in every version |
| Limits | Requests 64 KiB, responses 8 MiB, 2-second socket timeouts, up to 65 seconds for subscription reads. |
| Validation | Unknown versions, unknown fields, duplicate fields, malformed and truncated frames are rejected. |

Requests are `status`, `processes`, `subscribe`, `history`, `memory`, `stop` and `control`. Control operations are `settings`, `list`, `add`, `protect`, `pause`, `preview`, `recover`, `budget`, `audit`, `update` and `run`. Operations that loosen safety (unprotect, resume, action approvals, live recovery and loosening settings) carry `confirmed: true` only after the client has asked the user. The daemon checks every request against its own state. A client cannot bypass disable, pause, dry-run or protection. Recovery requests pin PID, creation time and executable, and the daemon rejects them if any of these changed.

The protocol version changes whenever a message changes. See [the protocol source](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-ipc/src/lib.rs) for message fields.

### Between versions

After an update, the old daemon runs until it is restarted. The daemon answers in its own version, so a client recognizes another version by the number in the answer and says "NeroCore was updated. Restart monitoring to finish." It offers the restart and starts no second daemon.

`{"version": N, "message": "stop"}` and its answer `"stopping"` are the same in every version and must never change. To restart, the client sends `stop` in the version of the running daemon, waits until the endpoint is gone and [starts](#starting-the-daemon) the installed one. It reaches exactly the process that answers on the private endpoint of this user. No process is searched for or signalled, so no other program can be stopped by mistake. If the answer is not a clear confirmation, the client reports an error and does nothing else.

| Client | Daemon | What happens |
| --- | --- | --- |
| Any | Same version | Normal |
| New | Older | The message above. The restart works. |
| From version 9 | Newer | "This program is older than the running NeroCore." The restart works and starts the version of the client. |
| 7 or 8 (0.1.0 to 0.2.0) | From version 9 | These clients read only their own version. The daemon therefore answers them in it. It accepts `stop` and refuses everything else with a text that `nerocore` prints. The old desktop app does not show it and says "Daemon unavailable". |

Accepting `stop` from versions 7 and 8 gives no new right. The endpoint already admits only programs of the same user, who can also end the daemon with a signal. Requests that read data, change settings or act on a process always need the same version.

### Files between versions

The configuration is strict, so an old version refuses a file with a setting that it does not know, and all rules with it. NeroCore therefore writes settings that came after 0.2.0 only while they differ from their default. A refused file is never written. While the daemon runs with safe defaults for that reason, it also does not delete old history, because the limits of the user are unknown. Journals and incident records are read line by line, and unknown lines are skipped and kept. [`tests/upgrade.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-daemon/tests/upgrade.rs) checks this with files of every released version.

## Memory breakdown

`memory` explains where all RAM is, including memory that no process shows. The daemon measures it in the client's thread when asked, never in the sampler. `nerocore memory` prints it. The arithmetic is in [`breakdown.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/breakdown.rs), the reading in [`linux/breakdown.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-platform/src/linux/breakdown.rs). Windows and macOS answer that it is not available.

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

Adding up the resident memory of an app's processes counts the memory they share once for each process. On Linux, a desktop that uses systemd starts each app in its own scope or service, and the kernel counts every page of that unit once. The process scan uses those figures. `nerocore apps` prints them, and the `processes` answer carries them in `apps`. The reading is in [`linux/apps.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-platform/src/linux/apps.rs), the grouping in [`apps.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/apps.rs).

| Figure | Source in the unit's cgroup folder |
| --- | --- |
| App memory, `app_bytes` | `anon + shmem` of `memory.stat` |
| File cache, `cache_bytes` | `file - shmem` of `memory.stat`, because `file` includes `shmem` |
| Swap, `swap_bytes` | `memory.swap.current` |
| Total, `total_bytes` | `memory.current`, which adds file cache and kernel memory. It makes apps look too big, so it is only in the JSON output. |

**Finding apps.** The scan reads `/proc/PID/cgroup` of each process and takes the first `.scope` or `.service` below the user's `app.slice`. Slices in between are followed, because systemd nests them: GNOME Terminal and programs started over D-Bus get a slice of their own, such as `app-NAME.slice/NAME.service`. Groups that an app creates inside its own unit belong to the app. A unit is read once per scan, when its first process is seen, so a unit without processes is not listed. The list holds 512 apps, and `truncated` says when there were more. Which apps are left out does not depend on their size.

**Names.** Units are often named after the launcher. An app opened from fuzzel runs in `app-niri-fuzzel-PID.scope`. NeroCore therefore finds the largest process in the unit and uses the name of the process that first ran the same program. The unit is shown as a detail, written as systemd writes it, with `\x2d` for a hyphen. Linux keeps only the first 15 bytes of a process name. If these are the start of the program's file name, the scan uses the whole file name, never the folder. Names that a program chose itself stay as they are. The name can change between scans when another program becomes the largest. The unit does not change while the app runs.

**Estimates.** Programs outside `app.slice`, such as the compositor, are grouped by installed program path. The path of a program that runs as root or another user is not readable, so these programs, such as system services, are grouped by name. Their app memory is the added resident memory and is marked with `estimate`. It counts shared memory more than once and includes mapped program files, so it is not comparable with a measured app. A unit without figures, for example without the memory controller, is estimated in the same way. Without cgroup v2, and on Windows and macOS, every app is an estimate and `unavailable` has the reason.

Limits of the measured figures:

- A terminal's unit contains everything started in that terminal, including builds. It is one app here.
- Memory is charged to the unit that touched it first. Shared memory and cached files that several apps use appear in only one of them.
- Memory stays charged to a unit after the process that used it has ended, until it is freed or the unit ends. Files in a tmpfs such as `/tmp` can keep app memory high.
- App memory does not match the [memory breakdown](#memory-breakdown). `anon` is part of Apps there and `shmem` is part of Files in RAM and shared memory. The breakdown also covers the whole system.
- Memory that graphics drivers take for an app may not be charged to it.
- Swap of one process is `VmSwap`, which leaves out shared memory. The swap of a unit includes it.

App and unit names go only to clients of the same user, never to history or logs. App names are also stored in [incident records](#incident-records), if the user turns them on.

The dashboard starts apps with a memory limit itself, without the daemon. The program that waits in the new scope until the limit is confirmed is the dashboard itself, called with `--limit-gate`. See [open an app with a memory limit](recovery.md#open-an-app-with-a-memory-limit).

The dashboard and the tray agent each hold a lock file and a private socket (`dashboard.sock`, `agent.sock`) in the same runtime directory. These accept one short text command per connection from the same user, such as `focus`, `page:3` or `quit`.

The dashboard shows a [welcome screen](desktop.md#the-first-screen) while there is neither a settings file nor the empty file `welcome-seen` in the state folder. It is not a setting, because the screen must also work without the daemon, and because 0.2.0 refuses a settings file with a setting that it does not know. The switches on it are normal settings and are saved by the daemon, with the usual confirmation.

`nerocore doctor --report` and **Copy diagnostics…** use one pure function in [`diagnostics.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/diagnostics.rs) of the engine, so both give the same text. It accepts only fixed words of the program, numbers and the digits of a version. Paths, names and error messages from the system or the daemon are compared with fixed lists and never copied. See [what is in the text](desktop.md#diagnostics-for-a-bug-report).

## Incident records

With `[incidents] enabled = true`, the daemon writes down what happens during a memory shortage, so that it can be explained later, even after a freeze and a hard reset. This is the only place where NeroCore stores app names. It is therefore off by default, and turning it on needs confirmation. The line types and the growth figures are in [`incidents.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/incidents.rs) of the engine, the files in [`incidents.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-daemon/src/incidents.rs) of the daemon.

**When.** A record starts at High pressure or above with at least moderate confidence, the same condition as a desktop warning. It also starts when the freeze guard signals an app, because the guard can be faster than the classification. It ends when pressure has been below High for 60 seconds. Pressure that comes back earlier continues the same record.

**Threads.** The sampler builds the lines and offers them to a queue of 64 messages. It never waits: if the queue is full, the entry is dropped and counted. App figures are prepared by the scan thread at the end of each scan. The guard and the recovery worker only add their actions to a short list, which the sampler collects. The `incidents` thread does all disk work, reads the system journal and deletes old records.

**Files.** Each incident is one file, `$XDG_STATE_HOME/nerocore/incidents/incident-<Unix time of the start>.jsonl`. It has one JSON object per line, and each object has one key, the line type. A reader skips lines that it cannot parse, such as a half-written last line. Sizes are bytes, times are Unix seconds. A measurement is `{"Value": n}` or `{"Missing": "reason"}`.

| Line | When | Content |
| --- | --- | --- |
| `start` | First line | Format version, time, cause, boot ID, daemon version, total RAM and swap |
| `sample` | Every 5 seconds and when the level rises | Time, level, available RAM, swap used, files in RAM and shared memory |
| `apps` | After each process scan, every 15 seconds by default | Time of the scan, the 5 largest apps and the 5 that grew most. `error` says why a scan has no figures. `partial` means that some processes or apps were left out. |
| `kernel_kills` | The kernel's counter rose | Number of processes. `while_down` marks those that ended while the daemon was not running. |
| `action` | The freeze guard or recovery acted | Who, the app name, the action, its outcome and the number of processes |
| `message` | At the end, from the system journal | Who ended a program (`kernel` or `systemd_oomd`), its name and, for the kernel, whether a memory limit was the reason instead of the whole computer |
| `journal` | At the end | `error` is null if the journal was read, or says why not |
| `lost` | After entries were dropped | Number of entries, because the disk was too slow, full or failed |
| `end` | Last, before `message` and `journal` | Time and how it ended, see below |

`message` lines describe kills that `kernel_kills` may have counted already, so the two must not be added.

**Growth.** An app is recognized between scans by its systemd unit, or by its program path or name if it has none. These keys stay in memory. Growth is app memory plus swap now, minus the lowest value of the last 5 minutes, and `seconds` is the time since then. An app that was not in the previous complete scan counts from zero and is marked `new`. Growth below 1 MiB is left out. Growth shows a likely cause, not proof.

**Names.** The lists can include programs of the system and of other users. Only display names are stored, never units, paths, command lines or process IDs. Names are untrusted text. Control and text direction characters are removed, a name that looks like a path is cut to its last part, and names have at most 40 characters. A name can still say something private, for example if a program is named after a project.

**How it ended.** A normal end is written at once. If the daemon finds a record without an end when it starts, it decides once and adds the line:

| `how` | Meaning |
| --- | --- |
| `recovered` | Pressure stayed below High for 60 seconds. For an unfinished record, the last sample was already below High. |
| `daemon_stopped` | The daemon was stopped normally during the shortage, for example at logout or shutdown. |
| `recording_off` | The setting was turned off. |
| `restarted` | The record stops, and the boot ID is different. The computer restarted before the daemon ran again. A freeze, a reset, a crash and a power cut look the same. |
| `daemon_lost` | The record stops, and the boot ID is the same. The daemon ended unexpectedly while the computer kept running. |
| `unknown` | The record stops, and there is no boot ID to compare, as on Windows and macOS. |
| `not_watched` | The daemon was not running. The record only says that the kernel ended processes meanwhile. |

For `restarted`, `daemon_lost` and `unknown`, the time in `end` is when the daemon noticed. The last known moment is in the last `sample`. If the daemon was not restarted after a kill and the computer restarted later, the result is also `restarted`.

**Kills while the daemon is down.** `state.json` in the same folder holds the boot ID, the kernel's last total and the time. It has no names. At the start, a higher total in the same boot, or any kills in a new boot, happened while the daemon was not running. They are added to the unfinished record of the same boot, or to a new record with the cause `missed_kills`. The total is saved at most every 5 seconds, so a kill just before a crash can be counted twice.

**System journal.** After a record has ended, the daemon runs `journalctl` once with fixed arguments and no shell. It looks for kill messages of the kernel and `systemd-oomd.service` in that time and boot. The limits are 3 seconds, 64 KiB and 32 messages. Only the fields above are kept, never the message itself. systemd-oomd names a unit, not a program, so its name is only known if the app was seen in a scan. Reading needs membership in `systemd-journal`, `adm` or `wheel`. Without it, `journal` says `PermissionDenied`. An empty result does not prove that nothing was killed, because a hard reset can lose the last messages.

**Limits.** At most 20 incidents, 5 MiB and 30 days. The oldest are deleted first, at the start, before each new record and once an hour, also while recording is off. One file has at most 256 KiB, about 45 minutes of full detail. Then the older three quarters of the file lose every second `sample` and `apps` line, so the start and the latest minutes are always kept. The folder is 0700 and the files are 0600.

**Disk writes.** Lines are appended and flushed with `fdatasync` each time, because a hard reset would lose anything that is only in memory. The disk can still lose them if it does not honour flushes. Each flush writes far more than the text, see [validation](validation.md#incident-records).

| Failure | Result |
| --- | --- |
| The disk stalls | The queue fills in about 5 minutes. Then entries are dropped and counted. Sampling, recovery and the guard go on. |
| The disk is full or the folder is not writable | Each new entry tries again, and at least every 10 seconds. Figures are dropped and counted. The start, kills, actions and the end are kept for the next try, at most 64. The daemon's log has one message. |
| The end cannot be written before the daemon stops | The next start reports `daemon_lost` or `restarted`. |
| A line is half written | The next write starts on a new line. The reader skips the damaged one. |
| A file has no readable line | It is deleted at the next start. |
| The system clock is wrong | Records from the future are the first to be deleted when a limit is reached. |

**Turning it off and deleting.** The setting applies at once. Turning it off ends the current record and deletes `state.json`. Existing records stay until they expire. `nerocore incidents delete` removes all records and `dismissed.json` without needing the daemon. A record that is being written ends there, and the next shortage starts a new one. `uninstall.sh --purge` removes the whole folder.

### Explaining records

`nerocore incidents` and **What happened?** on the History page turn a record into a few sentences. The rules are a pure function in [`incident_report.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/incident_report.rs) of the engine, so both say the same.

**Reading.** The clients read the files themselves. There is no request for it, for three reasons: after a freeze it must work before the daemon runs again, reading cannot disturb the sampler, and app names do not pass through the daemon. Files are only appended to or replaced as a whole, and damaged lines are skipped, so a record can be read while it is written. A client reads the 20 newest records and at most 512 KiB of each. The dashboard uses a thread of its own, lists the folder every 15 seconds and reads only new or changed files.

**What the sentences mean.**

| Text | Condition |
| --- | --- |
| Memory ran out | The level reached Emergency, or the kernel said that the whole computer was out of memory |
| Memory almost ran out | Critical, with at most 10% of RAM available at the lowest point |
| Memory ran low | Anything else |
| An app "grew the most" | It grew by at least 2% of RAM (and 128 MiB), and by at least as much as the others in the list together. A second app with at least half of its growth is named, too. |
| Several apps grew, none stands out | Their growth adds up to that much |
| No app was seen to grow much | Less than that. The largest app is named. |
| Files in RAM and shared memory grew | They grew by that much, and by more than any app. If one app grew the most and they grew by at least half as much, they are named as a part of it, because files in RAM count for the app that wrote them. |
| Files in RAM and shared memory used | No app grew much or it is not known, and they used at least a quarter of RAM |

The figures are those of the last process scan until the lowest available RAM, and of a scan up to 20 seconds after it. Growth is the larger of two values: the growth over five minutes in the record, and the difference to the lowest earlier size in the record, which shows a slow rise. If the scan is more than a minute away from the lowest point, or figures are missing, partial or estimated, the notes say so. The text names what grew and what was ended. It never says that an app caused the shortage.

**A record without an end.** Clients judge it like the daemon does at its next start, but write nothing. If the daemon runs and the boot ID is the same, the record is still being made.

**Times.** Files have Unix seconds. Clients ask the operating system for the UTC offset at each time, so summer time is right for old records: `localtime_r` on Linux and macOS, `SystemTimeToTzSpecificLocalTimeEx` on Windows. No time zone library is needed. A report states its offset and also gives the start in UTC.

**Telling the user once.** An unfinished record is one that ends with `restarted`, `daemon_lost` or `unknown`.

- *Notification.* The daemon sends it when it writes the verdict, which happens once for each record. It has the time but no app names, because others can see notifications on a locked screen. After a login, the notification service can start later than the daemon. Up to 6 tries are made, 15 seconds apart, until one succeeds. If the service does not answer within 2 seconds, the notification may still appear, so it is not sent again. Nothing is sent while desktop warnings are off.
- *Dashboard card.* It shows the newest unfinished record until the user chooses **Dismiss** or **See what happened**. The start times of the unfinished records are then saved in `dismissed.json` in the same folder, and only a new record brings the card back.

**Copy report.** The text has times, sizes, levels, the daemon's version and, unless hidden, app names. With **Hide app names**, which is on at first, each name is replaced with a number that is the same everywhere in the report.

## Storage and privacy

| Data | Linux location | Notes |
| --- | --- | --- |
| Settings | `$XDG_CONFIG_HOME/nerocore/config.toml` | Optional. Atomic 0600 saves. The daemon never overwrites a file it cannot parse. |
| History | `$XDG_STATE_HOME/nerocore/history/events-<hour>.jsonl` | Optional. 0600 files in a 0700 directory, 7 days and 50 MB by default. |
| Warning and recovery audits | `$XDG_STATE_HOME/nerocore/logs/` | Always on, capped at 256 KiB and 30 days. |
| Incident records | `$XDG_STATE_HOME/nerocore/incidents/` | Off by default. The only files with app names. 0600 files in a 0700 directory, at most 20 incidents, 5 MiB and 30 days. See [incident records](#incident-records). |
| Runtime sockets and locks | `$XDG_RUNTIME_DIR/nerocore/` | Removed or replaced on restart. |
| Exports | Chosen by the user | 0600, never overwrites an existing file. |

Journals store numeric measurements, levels, process identities (PID plus creation time) and the number of processes that the kernel ended. They never store process names, paths, command lines or environment variables. Incident records are separate, optional, and store app names. Desktop warnings include the names of up to three apps unless notifications are disabled. NeroCore sends no telemetry, opens no network connections and needs no network access.
