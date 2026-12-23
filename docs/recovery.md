# Recovery safety

**Recovery can lose unsaved work.** NeroCore ships with automation disabled and dry-run enabled. It never acts on a process unless a rule explicitly approves that action for that executable. Preview every policy with `nerocore recover --dry-run` before enabling live actions.

Implementation: [planner](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/recovery.rs), [rules](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/rules.rs), [daemon authorization](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-daemon/src/control.rs), [Linux actions](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-platform/src/linux/control.rs).

## Rules and commands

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
- `audit` shows the latest 256 recovery events, independent of optional graph history. Dispatch success gives no guarantee that memory was freed. The next sample records observed headroom. See below for Linux eligibility, cooperative requests and audit retention.

The Linux freeze guard is off by default. If you enable it, NeroCore can close or kill an eligible application without asking when memory is nearly exhausted. It can end the whole application if its processes share one scope and program. Unsaved work will be lost. `nerocore guard enable` asks for confirmation. `guard set` changes its thresholds, `guard disable` turns it off and the global pause stops it. It works only on Linux and only for applications in a systemd scope of their own or an [app service](#app-services-of-kde-plasma). On most desktops that is [not every application](faq.md#which-of-my-apps-can-the-freeze-guard-end). `nerocore doctor` says how many of your running applications it could end now, and names the others. Near its threshold the daemon samples up to ten times a second, and the guard keeps its code in RAM within your memory lock limit. In [1 GiB guest tests](validation.md#freeze-guard-under-real-memory-pressure), the protected heartbeat survived but sometimes ran late. Pressure outside the user's application scopes still triggered the kernel's OOM killer. See [below](#freeze-guard).

## Gates

The daemon checks every gate again immediately before dispatch, whether the request came from automation, the CLI, the dashboard, the tray or the hotkey.

1. **Switches.** `automation.enabled = true`, `dry_run = false` and not paused. A pause keeps monitoring and warnings active.
2. **Evidence.** A fresh sample with confident High or worse pressure, available RAM inside the critical reserve, and an accepted desktop warning followed by `grace_seconds` (15 s). The warning must belong to the current incident. A sampling gap, as after sleep, starts a new incident and a new grace period. Disabling notifications therefore disables pressure-based recovery.
3. **Target.** A rule must match the absolute executable, and the target must be identified by PID plus creation time. It must belong to the same user, sit in a user application scope or [app service](#app-services-of-kde-plasma) on Linux, and be unprotected. Unknown identity, ownership or protection denies the action. A protected program stays protected when it is upgraded while running. An approval does not cover the replaced program until it restarts. NeroCore never acts on itself, on root or elevated processes, or on protected system processes. Child tracking never grants an action. With `track_children`, all parents of the target must be known up to the systemd user manager, or the action is denied. A program that outlives the parent that started it no longer counts as its child.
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

- **It helped.** The guard stays ready. Its next check can end another application, after the same steps and checks and one more look (see below).
- **It did not help.** The guard ends nothing more until memory recovers. Memory held by temporary files in RAM (tmpfs) or shared memory is not freed by ending a process.

The guard sees only the net change. If other applications take the memory as fast as it is freed, the guard counts that as no help and stops, although the action did free memory. This avoids ending one application after another without a visible gain, but it can leave a fast shortage to the kernel's OOM killer. Memory freed by something else at the same time can also make an action look helpful.

Before every further action, the guard looks whether a program that it may not end takes the memory: one of the system or another user, a protected one, or an app out of its reach. Right after each signal it notes how much memory every program has, in RAM and swap. When memory is low again, it compares. If one program out of reach, with all processes of the same name and user together, grew by at least 64 MiB and by at least half of what was given back, ending more applications would only feed it. The guard then ends nothing more until memory recovers, and names that program in one notification and in `nerocore guard show`.

- Growth decides, not size. A virtual machine or database that is large but does not grow changes nothing, and neither does one that grows less than your applications do.
- "Given back" is the larger of two figures: the most by which available memory rose, and the growth of all programs together.
- The first action of a shortage is never held back or delayed. The first look follows its signal.
- The guard remembers this when memory recovers for a moment. It forgets it after 60 seconds without a shortage, or after a pause.
- If the figures of some processes could not be read after the signal, the guard goes on as if nothing had grown. Shared memory counts once per program, and mapped files do not count.

In every case the guard acts at most `max_actions` times per `window_seconds`. `nerocore guard show`, `doctor` and the dashboard show why it is holding back.

These rules always apply, whether or not the guard is on:

- It acts only on your own processes in a systemd user application scope or [app service](#app-services-of-kde-plasma). It never touches protected executables, children of a protected rule with `track_children`, NeroCore, session services, root or elevated processes, or other users' processes.
- The global pause (`nerocore automation pause`) also stops the guard. `dry_run = true` records what it would do and ends nothing.
- Its close threshold must be below the free memory left at Critical pressure, so the Critical warning comes first.
- It cannot act without scopes or app services. `nerocore doctor`, `nerocore guard show` and the Automation page explain why the guard is unavailable. It is also unavailable while no process runs that it could end, so it is never shown as ready without a target. This is checked every 10 seconds while the guard is on. `doctor` fails while an unavailable guard is on, unless no application is open.
- Those three places also compare the menu entries of the applications that run now with the processes that the guard could end. They say how many it could end, and name those that are out of its reach or protected. A program without a menu entry is not counted. Clients do this themselves. The daemon does not know the names.

### App services of KDE Plasma

KDE Plasma 6 starts an app from its menu as a service, not as a scope: `app-org.kde.kate@2759a53ca22c46ea9c73f51b2de69c0d.service`. The freeze guard and recovery rules treat such a unit like a scope if all of this is true:

- It is directly in `app.slice`, and its name is `app-`, the app, `@`, exactly 32 lowercase hexadecimal digits and `.service`. Apps that start at login have `@autostart` there, services that D-Bus starts have `dbus-` in front, and NeroCore's own is `nerocore.service`. All of these are left alone, like every other service.
- A program created the unit while the session runs, so its file is in `/run/user/UID/systemd/transient`, and the file can be read.
- The file says `ExitType=cgroup`. Without it, systemd ends every process of a service when the main one ends, including those that you protect.
- The file has no `Restart=` other than `no`, so that systemd does not open the app again. Settings that you made for all services at once, in a `service.d` folder, are not looked at.

Every other check is the same as for a scope: the user, no capabilities, a known program that is not a session program, protected paths, tracked children, and no groups inside when the whole unit is ended. After a kill, systemd lists the unit as failed until the next login or `systemctl --user reset-failed`.

## Run a command with a memory limit

`nerocore run --limit SIZE [--soft SIZE] [--name NAME] -- COMMAND...` starts one command in its own systemd scope, so that a big job cannot use all of the RAM. It works without the daemon and is Linux only. This and [**Open app with limit…**](#open-an-app-with-a-memory-limit) in the dashboard are the only features that create a scope. NeroCore never moves a running application into one.

Sizes are whole numbers with `M` or `G`. The units are binary, so 1G is 1024M. The smallest limit is 64M.

| Setting | Effect |
| --- | --- |
| `--limit` (`memory.max`) | The job cannot use more. When Linux cannot free enough of the job's memory, it ends a process in the job. |
| `--soft` (`memory.high`) | Off by default. Above it, Linux takes back file cache and then makes the job wait. A job that needs this memory can become so slow that it seems to hang: in one test, the last 7 MiB below a 64 MiB limit took 18 seconds instead of half a second. Use it only for jobs whose memory is mostly file cache. |
| Swap (`memory.swap.max`) | Always 0. Otherwise the job could go on filling swap after it reached its limit. |

File cache and files that the job writes to a tmpfs such as `/tmp` count towards the limit. Several jobs, or a job and your other applications, can still use up the RAM together. `nerocore run` warns when the limit is above the RAM that is available at the start.

**Before the command starts**, NeroCore checks for cgroup v2, your session's systemd user manager and the memory controller. It then creates the scope, reads the limits back and only then starts the command. If anything is missing, the command does not run. The terminal, input, folder, environment and Ctrl+C work as usual, and no shell changes the arguments. SIGINT, SIGQUIT, SIGTERM and SIGHUP sent to `nerocore` are passed on to the command.

**When the job reaches its limit**, Linux ends one process in it, usually the largest. systemd then asks the rest of the job to stop (`OOMPolicy=stop`, systemd 253 and later) and ends what is left after its usual stop time, 90 seconds by default. A build therefore stops as a whole, and tools such as `make` can delete half-written files. **Unsaved work in the job is lost.** With older systemd, the other processes keep running.

NeroCore then says what the kernel's counters of the scope show: that the job reached its limit and Linux ended a process in it, or that memory ran out elsewhere. systemd removes a scope about a millisecond after its last process ends, so the counters can be gone. NeroCore then asks systemd whether it saw a kill in this job. If a limit among your applications was reached at the same time, which `app.slice` still shows, it says that the job most likely reached its limit. Otherwise it says that the reason is not known. SIGKILL alone is never reported as a reached limit.

| Exit code | Meaning |
| --- | --- |
| The command's own | The command ran and ended by itself. |
| 128 + signal | The command was ended by a signal, such as 130 for Ctrl+C, 137 for SIGKILL and 143 for SIGTERM. |
| 125 | NeroCore failed or its arguments are wrong. The command did not run, unless the message says that NeroCore lost track of it. |
| 126, 127 | The command cannot be run, or was not found. |

A command can use the codes 125 to 127 itself. If they come from NeroCore, it also prints a line that starts with `nerocore:` and says that the command was not started. All messages go to standard error, because standard output belongs to the command. With `--json`, before `--`, they are one JSON object per line: `warning`, `started`, `ended` or `error`. Messages from `systemd-run` itself stay plain text.

Processes that the command leaves in the background stay in the scope and keep the limits. If `nerocore` itself is killed, the job goes on with its limits.

The scope is a normal application scope named `nerocore-run-[NAME-]PID-ID.scope` in `app.slice`. `nerocore apps` lists it, rules apply to it, and **the freeze guard can end the job** when the whole computer runs out of memory, like any other application.

## Open an app with a memory limit

**Open app with limit…**, at the top of every page of the dashboard, does the same for an installed app: search for it, choose a limit and open it. It uses the same scope, checks and limits as `nerocore run`, without a soft limit and without swap. Linux only. The daemon is not needed.

**If the app reaches the limit, Linux may close it and unsaved work may be lost.** With systemd 253 and later the whole app stops, even if only one of its processes, such as a browser tab, was ended.

**Which apps are listed.** NeroCore reads the desktop entries in `$XDG_DATA_HOME/applications`, in `applications` below each folder in `$XDG_DATA_DIRS`, and in the export folders of Flatpak and Snap. It follows the [Desktop Entry Specification](https://specifications.freedesktop.org/desktop-entry-spec/latest/): the first file with an ID replaces the later ones, and hidden apps, apps for another desktop and apps whose `TryExec` is not installed are left out. Damaged files and files whose program is missing are only counted. The command is split by NeroCore and never given to a shell. Like GLib, it also accepts single quotes and quotes inside an argument. Files must be regular files of at most 512 KiB, and at most 4000 apps are listed.

| App | What happens |
| --- | --- |
| Needs a terminal | It cannot be opened here. The dialog shows the `nerocore run` command to type instead. |
| Can only be started by D-Bus | It cannot be opened here, because the session bus starts it outside of the limit. |
| Seems to be running already | A warning. Many apps only open a new window in the running copy, where the limit does not apply. A copy is recognized by its program or systemd unit, so some are missed. |
| Flatpak, Snap | A warning. Both normally move their apps to a scope of their own, where the limit does not apply. |
| Chrome, Chromium and many apps built on them | They also move to a scope of their own. This is noticed after the start. |

**After the start**, NeroCore follows the app's processes for a minute and compares them with the scope. After five seconds it says whether the limit applies, applies only to a part of the app, or does not apply because the app moved, and to which unit. If the program ended at once, it says so. An app that moved keeps running without a limit. NeroCore does not close it.

**What the app inherits.** It starts in its `Path` folder or else in your home folder, with the environment of the dashboard except for the dashboard's own graphics driver choice, activation tokens and systemd service variables. It gets no open files, no terminal and no input, and its output is discarded.

**Closing the dashboard** does not close the app, and its limit stays. Only the dashboard can say that this app reached its limit, so after it is closed nobody does. The daemon's notice that Linux ended a process still appears, without a name. One dashboard watches at most 16 such apps at a time.

The scope is named `nerocore-run-APP-PID-ID.scope`, so the journal contains the app's ID, as it does when a desktop starts an app in a scope.

## Other out-of-memory killers

NeroCore is not the only program that can end an application when memory is low. `nerocore doctor`, its `--json` output (`daemon.killers`) and the dashboard (Automation, **Other out-of-memory killers**) show what else was found. This is information, not a fault, and `doctor` stays healthy. NeroCore never changes, stops or configures these tools. Linux only.

| Killer | What it does | How NeroCore finds it |
| --- | --- | --- |
| Linux kernel | Ends a process when memory cannot be freed for the whole computer, or inside a control group that reached its limit | The `oom_kill` counter in `/proc/vmstat` |
| systemd-oomd | Ends whole control groups, depending on its settings, when memory stalls or swap fills | A process named `systemd-oomd` |
| earlyoom | Ends one process when free memory and swap fall below its limits | A process named `earlyoom` |
| nohang | Like earlyoom, with more rules | A process named `nohang`, or a Python process in `nohang.service` or `nohang-desktop.service` |

**They do not coordinate.** Each tool uses its own limits, so whichever reaches its limit first acts first, and two can act in the same shortage. If another tool frees memory before the freeze guard acts, the guard reads the higher value and does nothing. The guard can count memory freed by another tool as its own success. If you use one of these tools, you may not need the freeze guard.

**Only system services count.** The process must belong to root, a system account (user ID 1 to 999) or a systemd dynamic account (61184 to 65519). A program with the same name that you or another user started without root is not shown, because the name alone proves nothing. That includes your own copy of earlyoom or nohang, although it can end your applications. nohang without systemd is found only if its process is named `nohang`. If `/proc` hides the processes of other users, NeroCore says that it cannot tell.

**The kernel's counter.** It rises by one for each process that the kernel's out-of-memory killer selects.

- It covers the whole computer, including containers and applications that reached a memory limit of their own while plenty of RAM was free. That includes a limit that you set with `nerocore run`, **Open app with limit…** or the `enforce` step. Linux chooses the process to end, not NeroCore. The counter does not say which limit was reached or which process ended, so NeroCore does not say either.
- It also rises when someone asks the kernel for a kill with the SysRq key `f`.
- It does not rise when a program ends another one. Kills by systemd-oomd, earlyoom, nohang and NeroCore's freeze guard and rules are normal signals, also through `cgroup.kill`.
- It leaves out a process that was already exiting, and other processes that shared the memory of the one selected.

The first reading after the daemon starts is only a starting point. When the counter rises, NeroCore records the number of processes in the history and the warning audit, without names. Kills within one minute share a record. If desktop notifications are on, it sends one, then none until `notifications.cooldown_seconds` has passed. This notification never counts as the pressure warning that recovery waits for. Kills are not added to the recovery audit (`nerocore audit`), which holds only what NeroCore did. Kills while the daemon was not running are part of the total in `doctor`, but have no record, unless [incident records](architecture.md#incident-records) are on.

To see which process the kernel ended, run `journalctl -k -g "Killed process"`. For systemd-oomd, run `journalctl -u systemd-oomd`. Both may need administrator rights.
