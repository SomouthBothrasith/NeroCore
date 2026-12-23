# Known limitations

NeroCore reduces the risk of a memory-exhaustion freeze. It cannot guarantee that a system will never freeze. Every threshold is a tunable heuristic.

## Platforms

- Only Arch Linux x86_64 with kernel 7.3 has been tested natively. The release archive and the packages need glibc 2.35 or newer. They were tested in containers of [other distributions](platforms.md#tested-linux-systems), but without their own kernel, systemd session, notifications, tray or graphics card. On older glibc, build from source.
- Before Linux 6.4, a normal user cannot subscribe to memory stall events. NeroCore then notices a sudden stall at its next regular reading instead of at once.
- Windows 10, Windows 11 and macOS adapters compile and pass Clippy but have never run natively. They are experimental. On those systems, only cooperative release and advisory budgets exist. See the [outstanding native checks](platforms.md#outstanding-native-verification).
- The `.deb` and `.rpm` packages are single files without a repository, so `apt upgrade` and `dnf upgrade` do not update NeroCore. They are not signed.
- A package cannot stop or restart the programs of each user. After an update, the old daemon runs until you restart it. After a removal, it runs until you stop it. See [how to update](install.md#ubuntu-and-debian) and [remove](install.md#remove).

## Detection

- Commit forecasts need strict overcommit (`vm.overcommit_memory = 2`), which few desktops use.
- Stall evidence needs PSI. Kernels built without PSI, or booted with `psi=0`, fall back to RAM, swap and fault counters with lower confidence.
- Forecasts assume a steady trend. Sudden allocations can outrun a 250 ms sampling interval, so NeroCore may only see the result.
- Growth scores flag candidates, not leaks. Resident memory double-counts shared pages. Private memory is measured on a rotating subset of processes. Scans cover at most 4096 processes.
- Process scans cost about 100 µs of CPU per process. With 2,400 processes, 1-second scans use a quarter of one core, while the default 15-second interval uses about 2%. Measuring apps adds about a quarter to the cost of a scan.
- Memory per app needs a desktop that starts each app in its own systemd unit. Elsewhere totals are estimates that count shared memory more than once. Everything started in a terminal counts as one app, and memory shared between apps is charged to only one of them. See [memory per app](architecture.md#memory-per-app).
- The memory breakdown cannot say which driver or program holds the memory in Other. Many graphics drivers report nothing to Linux. Files in RAM inside containers or other private mounts count in the totals, but their folders are not listed.
- Other out-of-memory killers are found only if they run as system services under their usual names. The kernel's kill counter does not say which process ended or whether the whole computer was short of memory. See [other out-of-memory killers](recovery.md#other-out-of-memory-killers).
- A sampling gap longer than twice the normal interval, such as sleep or a stalled sampler, discards rates and starts a new warning grace period. Very slow systems can therefore delay recovery. They cannot authorize it early.

## Warnings and recovery

- Pressure-based recovery needs a delivered desktop warning. Without a notification service, NeroCore warns in its own clients only and never acts automatically.
- Disruptive steps (pause, close, terminate, enforce) exist only on Linux. They need a same-user process in a systemd user application scope or [app service](recovery.md#app-services-of-kde-plasma). Close only applies to processes that handle SIGTERM.
- Cooperative release needs applications that implement the NeroCore release socket. None are known yet.
- Budget enforcement needs an existing dedicated `nerocore-NAME.scope`. Budgets never create scopes, and NeroCore never moves running processes. A write can partially succeed.
- `nerocore run` and **Open app with limit…** are the only features that create a scope, and only for the program they start. It needs Linux with cgroup v2 and a systemd user manager. It cannot limit a program that is already running, or a program that hands its work to one that is, such as a browser that opens a new window in the existing copy. Memory that graphics drivers take for the job may not count. See [run a command with a memory limit](recovery.md#run-a-command-with-a-memory-limit).
- **Open app with limit…** cannot keep an app inside its limit. Flatpak, Snap, Chrome, Chromium and many apps built on them move to a scope of their own when they start. NeroCore notices this and says so, but the app then runs without a limit. A program that starts another one and ends within a fraction of a second can be missed. Real Flatpak, Snap and browser apps were not tested. See [open an app with a memory limit](recovery.md#open-an-app-with-a-memory-limit).
- A successful dispatch does not prove memory was freed. Cooldowns and escalation progress reset when the daemon restarts.
- Any process running as the same user can connect to the daemon. This is the trust boundary of a per-user tool.
- The freeze guard works on Linux only, and only for applications that the desktop started in a systemd scope of their own, or as an [app service](recovery.md#app-services-of-kde-plasma) like KDE Plasma 6, directly in `app.slice`. On GNOME, Files, GNOME Terminal with its tabs and some others are not among them. On KDE Plasma, Konsole with its tabs and applications that start at login are not. If an application out of its reach fills the memory, the guard can end another one that is not the cause. It then [looks who took the memory](recovery.md#freeze-guard) and usually stops after the first. A program that takes less than half of it, or that only grows more than a minute later, is not recognized. `nerocore guard show` names the open applications out of its reach. It waits until free swap is nearly used up. With swap on a slow disk, the computer can stall for minutes before that: in a [desktop test](validation.md#the-freeze-guard-with-slow-swap) with 30 MB/s, all programs stood still most of the time for more than 200 seconds while the guard did nothing. systemd-oomd, which Ubuntu and Fedora turn on, usually acts earlier in such a case. It may end the application you are using, and unsaved work in it is lost. It ends a whole application scope only when every process in it runs the same program. Otherwise it ends one process, so an application whose memory is spread across different programs may need several actions. The guard acts again only while each action raises usable memory by at least 64 MiB, and at most `max_actions` times per `window_seconds`. Otherwise it stops until memory recovers, even if the action freed memory that other applications took at once. Near its threshold the daemon samples ten times a second, but memory filling faster than 4 GiB a second can still pass the threshold between two samples. The guard keeps about 3.5 MiB of its code and buffers in RAM. With a memory lock limit below that, it runs unlocked and can be slowed when its code is paged out. In 1 GiB KVM guests, the heartbeat sometimes ran late and the kernel still intervened when the memory consumer ran outside the user's application scopes. These tests cannot establish responsiveness in a full desktop session. See the [guest test results](validation.md#freeze-guard-under-real-memory-pressure).

## Desktop

- On the Intel/NVIDIA test laptop the default dashboard averaged 67 MiB in 1.0.0 and 56 MiB in an earlier version. The explicit Mesa-only run of that earlier version used 54 MiB, including 14.81 MiB anonymous memory. Other runs exceeded 15 MiB private. With every driver loaded the dashboard can exceed the 80 MB goal. Software rendering averaged 114 MiB and 9% of one core. A display driven by NVIDIA and a single-GPU machine remain untested. See [validation](validation.md#dashboard-by-graphics-driver).
- The title bar of the window belongs to the desktop. On GNOME it stays dark in the light theme, and on KDE Plasma it follows the colours of the desktop.
- The smaller text and icon font set covers the interface and test fixtures. Some process names, including those with emoji, may show missing glyphs.
- The tray runs after the dashboard closes by default. It used 6.7 MiB and 0.117% of one core in the Linux release test. CPU cost varies with changes in the readings and the host's property requests.
- Global hotkeys work on X11 only. On Wayland, bind `nerocore-gui --run-recovery` to a compositor shortcut.
- The tray icon needs a StatusNotifierItem host, such as KDE Plasma, waybar or a GNOME AppIndicator extension.

## History

- Under overload or disk failure, history events can be dropped. Drops and storage errors are reported. A crash can lose up to 30 seconds of unflushed history.
- Retention is approximate to one hour. Disabling history keeps existing files.
- Incident records need High pressure for some seconds. A burst that the kernel ends sooner leaves only the kill count in the history. App figures are as old as the last process scan. A freeze, a reset and a power cut look the same afterwards. The explanation names the app that grew the most, which is a likely cause and not proof. An app that fills the memory within seconds can be gone before a scan sees it.

## Upgrades

- The desktop app, the command line and the daemon must have the same version. After an update, a restart of monitoring brings them together. See [Update](install.md#update).
- A desktop app or tray of 0.1.0 to 0.2.0 that is still open after the update says "Daemon unavailable". Close it and open it again.
- 0.2.0 and older versions refuse a settings file in which incident recording is on. They then use safe defaults, without your rules and protected apps, and delete history older than 7 days. [Turn recording off](install.md#go-back-to-an-older-version) before going back.
- Saving settings from NeroCore rewrites the configuration file and drops comments.
