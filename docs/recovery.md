# Recovery safety

**Recovery can lose unsaved work.** NeroCore ships with automation disabled and dry-run enabled. It never acts on a process unless a rule explicitly approves that action for that executable. Preview every policy with `nerocore recover --dry-run` before enabling live actions.

Implementation: [planner](../crates/nerocore-engine/src/recovery.rs), [rules](../crates/nerocore-engine/src/rules.rs), [daemon authorization](../crates/nerocore-daemon/src/control.rs), [Linux actions](../crates/nerocore-platform/src/linux/control.rs).

## Gates

The daemon checks every gate again immediately before dispatch, whether the request came from automation, the CLI, the dashboard, the tray or the hotkey.

1. **Switches.** `automation.enabled = true`, `dry_run = false` and not paused. A pause keeps monitoring and warnings active.
2. **Evidence.** A fresh sample with confident High or worse pressure, available RAM inside the critical reserve, and an accepted desktop warning followed by `grace_seconds` (15 s). The warning must belong to the current incident. A sampling gap, as after sleep, starts a new incident and a new grace period. Disabling notifications therefore disables pressure-based recovery.
3. **Target.** A rule must match the absolute executable, and the target must be identified by PID plus creation time. It must belong to the same user, sit in a user application scope on Linux, and be unprotected. Unknown identity, ownership or protection denies the action. A protected program stays protected when it is upgraded while running. An approval does not cover the replaced program until it restarts. NeroCore never acts on itself, on root or elevated processes, or on protected system processes. Child tracking never grants an action.
4. **Budget.** If the rule sets `soft_mib` or `hard_mib`, the process must have reached it.
5. **Limits.** At most `max_actions` (3) per `window_seconds` (300 s), a `cooldown_seconds` (60 s) wait between actions under the same rule, and a fresh sample after every attempt before another step. Failures count against the allowance and never unlock a later step.

## Steps

Approved steps run in a fixed order. Each runs only if the rule lists it and the platform supports it.

| Step | Effect | Extra requirement | Platforms |
| --- | --- | --- | --- |
| `release` | Asks a cooperating application to free memory over a private socket (`NeroCore/1 release` → `ok`) | The application implements the endpoint | Linux, Windows and macOS (experimental) |
| `pause` | SIGSTOP, then SIGCONT after 250 ms | `disposable = true` | Linux |
| `close` | SIGTERM through a pidfd, only if the process handles SIGTERM | Critical or Emergency pressure | Linux |
| `terminate` | SIGKILL through a pidfd | `disposable = true`, `allow_termination = true` and confident Emergency pressure | Linux |
| `enforce` | Writes `memory.high` and `memory.max` for a dedicated existing systemd scope | `scope`, `accept_limit_risk = true` and a confirmed manual request | Linux, cgroup v2 |

Pausing can stall work without freeing memory. Termination can corrupt files. A memory limit applies to the whole scope until it is changed or the scope ends. Limits can cause allocation failures, stalls or the termination of the workload. A partial write is possible, so inspect the scope with `nerocore budget --pid PID` after any failure.

## Manual requests

`nerocore recover --pid PID --start-ticks TICKS --action ACTION` previews the decision, asks for confirmation and sends the PID, creation time and executable shown. The daemon rejects the request if any of them changed. `--yes` skips the prompt but no other check. The dashboard, tray and the `nerocore-gui --run-recovery` shortcut run the configured policy with all of the gates above.

## Evidence after an action

A successful dispatch means only that the request reached the process. Each attempt, outcome and the next sample's available memory are written to the recovery audit (`nerocore audit`, 256 KiB and 30 days). Automatic recovery decides every second. While it holds back or runs dry, it records a target again only when the decision changes or a new shortage begins. Every manual request is recorded. NeroCore does not claim an action freed memory or prevented a freeze.

## Freeze guard

> **Validation.** [Guest tests](validation.md#freeze-guard-under-real-memory-pressure) compare the freeze guard with the kernel’s OOM killer alone under real memory pressure in disposable guests. The guard cannot guarantee that other applications will stay responsive.

The freeze guard runs independently of rule-based recovery. It is off by default. Turning it on is your approval for it to end your own applications without asking, so it needs confirmation in the CLI (`nerocore guard enable`) and the dashboard (Automation, **Freeze guard**). **Unsaved work in the application it ends is lost.**

The guard runs in its own thread in the daemon. It checks memory every second, and at once when a sample shows available memory below the close threshold. As memory approaches that threshold, the daemon samples more often, up to ten times a second, using a 4 GiB/s estimate to shorten the sampling interval. A burst or a delayed sample can still leave the kernel's OOM killer to act first. When the guard is on, it keeps its code, its stack and its buffers in RAM, within your memory lock limit (`ulimit -l`, `LimitMEMLOCK` for systemd user services). About 3.5 MiB is needed. If the limit is lower, nothing is locked, `nerocore guard show` and `doctor` show a warning, and the guard still works. It does not wait for a warning, a grace period, a notification service or any client. When available memory is below the close threshold, and free swap is at or below `swap_percent`, it:

1. Lists your own processes in desktop application scopes and skips the ineligible ones (see below). It prefers a process that a rule marks `disposable`, then the highest kernel OOM score, then the largest resident set. It ends the target's whole application scope instead when every process in the scope runs the same program, all of them are eligible, and the target holds less than half of the scope's memory, as with a browser and its tab processes. A scope that also holds another program, such as a terminal with its shells, is never ended as a whole.
2. Reads memory again. If memory recovered, or the guard was paused, it does nothing.
3. Pins the process, or every process in the scope, with a pidfd and checks identity, executable and eligibility again. It sends SIGTERM, or SIGKILL if memory is already below the kill threshold. A process that changed is not signalled. If a process in the scope fails the check, the guard signals the target alone.
4. Waits up to `term_wait_seconds`, checking every 100 ms. If memory recovers while the application closes, it stops waiting. If memory falls below the kill threshold, or the application is still running when the wait ends, it sends SIGKILL, to a whole scope through `cgroup.kill`. It then asks the kernel to free the killed processes' memory at once (`process_mrelease`, Linux 5.15 and later). A pause during the wait prevents the kill.
5. Waits up to one second for the memory to return. It then writes the target, signals, outcome and available memory before and after to the recovery audit (`nerocore audit`), and sends a desktop notification if notifications are on.

If memory is still low after that, the next step depends on whether the action helped. It helped if the application ended and usable memory rose by at least 64 MiB, measured from just before the signal to the end of step 5. Linux keeps recently freed memory on per-CPU lists for some seconds and does not count it as available. The guard includes these lists here, and before it ends anything else in the same shortage. They never delay its first action.

- **It helped.** The guard stays ready. Its next check can end another application, after the same steps and checks.
- **It did not help.** The guard ends nothing more until memory recovers. Memory held by temporary files in RAM (tmpfs) or shared memory is not freed by ending a process.

The guard sees only the net change. If other applications take the memory as fast as it is freed, the guard counts that as no help and stops, although the action did free memory. This avoids ending one application after another without a visible gain, but it can leave a fast shortage to the kernel's OOM killer. Memory freed by something else at the same time can also make an action look helpful.

In every case the guard acts at most `max_actions` times per `window_seconds`. `nerocore guard show`, `doctor` and the dashboard show why it is holding back.

These rules always apply, whether or not the guard is on:

- It acts only on your own processes in a systemd user application scope. It never touches protected executables, children of a protected rule with `track_children`, NeroCore, session services, root or elevated processes, or other users' processes.
- The global pause (`nerocore automation pause`) also stops the guard. `dry_run = true` records what it would do and ends nothing.
- Its close threshold must be below the free memory left at Critical pressure, so the Critical warning comes first.
- It cannot act without scopes. `nerocore doctor`, `nerocore guard show` and the dashboard explain why the guard is unavailable, for example when the desktop does not start applications in their own scopes, and `doctor` fails while an unavailable guard is on.
