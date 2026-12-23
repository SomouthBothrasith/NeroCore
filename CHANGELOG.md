# Changelog

## 1.0.0 — 2026-12-23

Settings, rules, protected apps and history are kept. Run `nerocore-gui --quit; nerocore daemon stop` before updating. See [Update](docs/install.md#update), also before going back to an older version.

- Added `nerocore run --limit 8G -- make -j12`, which runs a command with a memory limit, so that a big job cannot fill the RAM. The command never starts without its limit, and its exit code is kept. Linux with systemd only. See [how it works](docs/recovery.md#run-a-command-with-a-memory-limit).
- Added **Open app with limit…** to the desktop app. Choose an installed app and a memory limit, then open it. NeroCore checks after the start whether the limit applies, because Flatpak apps, Chrome and some others move out of it. Linux with systemd only. See [how it works](docs/recovery.md#open-an-app-with-a-memory-limit).
- The messages about programs that Linux ended no longer say that NeroCore had no part in it, because the limit that was reached can be one you set with NeroCore.
- Added incident records, off by default. When turned on under **Settings**, NeroCore writes down what happens during a memory shortage, so that a freeze can be explained after a restart. The records contain app names and stay on this computer, for at most 30 days, 20 records and 5 MiB. Turning it on needs confirmation. `nerocore incidents delete` removes them. See [incident records](docs/architecture.md#incident-records).
- Added **What happened?** on the History page and `nerocore incidents`, which explain a recorded shortage in a few sentences, for example "Memory ran out at 14:32. firefox grew the most: 3.1 GiB in 4 minutes. The PC restarted before memory recovered." After a shortage that ended with a restart or a crash, one notification and one card on the Dashboard point to it. **Copy report** can hide app names. All of this also works while the daemon is not running, except the notification.
- The desktop app has a new layout and new colours: black with crimson, or paper with ink and the same crimson. A slim menu with large icons replaces the side bar, pages have no boxes, and what a page is about stands in a panel beside it and stays in sight. The settings `theme = "dark"` and `"light"` stay as they are. The seal and the icon keep their shapes.
- The Dashboard now has one large gauge and one plain sentence that says whether your computer is fine, why, and what to do. When memory runs low, it leads to the largest app on the Processes page, and it never closes anything by itself. **Where did my RAM go?** shows three parts, and all of them under **All parts**. The exact figures from the old cards are under **Details** at the bottom of the page.
- The Automation page now says first whether NeroCore can close anything right now, and what. A lock at the top of every page says it in a few words. You can protect a running app there without typing its path.
- Settings now has six groups. The pressure levels and warning times moved there from the Automation page, under **Warnings**. Settings that apply after a restart have a **Restart monitoring…** button, which asks first.
- On the Processes page, the details are now beside the list, which shows only the most useful columns unless you select **All columns**. The details of a process say before you ask when NeroCore would refuse to close it.
- Everything in the desktop app that can be clicked is now at least 28 pixels high, and levels of pressure can be told apart without colour, by a sign, words and the shape of the gauge.
- The list of high pressure periods on the History page is now called **When memory was low** and shows the time of each.
- `nerocore status --json` and `monitor --json` now include files in RAM and shared memory (`shared_bytes`).
- **Where did my RAM go?** and `nerocore memory` now have two parts, **In use** and **Available**, with the same totals as the figures on the Dashboard. The part of the file cache that Linux does not give away has its own row, **Kept by Linux**. Before, the used rows added up to less than **RAM in use**.
- The Linux release archive now needs glibc 2.35 instead of 2.43, so it starts on Ubuntu 22.04 and newer distributions. See the [tested systems](docs/platforms.md#tested-linux-systems).
- Added `.deb` and `.rpm` packages with the programs of the release archive, tested on Ubuntu, Debian and Fedora. They include manual pages. Installing them starts nothing, and removing them keeps the settings of each user. See [how to install](docs/install.md).
- Added build files for two Arch Linux packages for the AUR, `nerocore-bin` with the released programs and `nerocore` from source. Installing them starts nothing, and removing them keeps the settings of each user.
- Added a short welcome screen to the desktop app, shown once to new users. It says what NeroCore does and that it closes nothing by itself, can start monitoring, and has optional switches for start at login and incident recording. People who already have a settings file do not see it. **Show the welcome screen** in Settings opens it.
- Added **Copy diagnostics…** in Settings and `nerocore doctor --report`, a text for public bug reports. It leaves out names of people, computers, apps, files and folders, is shown before it is copied and is never sent. See [what is in it](docs/desktop.md#diagnostics-for-a-bug-report).
- Added [questions and answers](docs/faq.md), such as "Why is my RAM full?" and "Why is there no button to free RAM?". The README is now short, and its reference parts are in `docs`.
- Added forms for bug reports and ideas on GitHub.
- `nerocore doctor` now names a second installed copy, for example one in `~/.local` beside a package, because the wrong version can start.
- Fixed the desktop app crashing at start on X11 when libxkbcommon-x11 is not installed. It now says which libraries are missing.
- After an update while NeroCore runs, the desktop app and `nerocore` now say "NeroCore was updated. Restart monitoring to finish." instead of a protocol error. **Restart monitoring** and `nerocore daemon restart` replace the old daemon, also that of 0.1.0, 0.1.1 and 0.2.0, and ask first. A desktop app or tray of these versions that is still open says "Daemon unavailable" and must be closed and opened again.
- The settings file now contains the setting for incident records only while it is on, so that 0.2.0 can still read the file.
- If the settings file cannot be read, the daemon no longer deletes history that is older than the default 7 days.
- When starting the service, NeroCore now lets systemd read a service file that an update replaced.
- All four programs now have `--help` and `--version`. Before, `nerocore-daemon --help` started monitoring.
- Fixed the freeze guard ending a child of a protected program with `track_children` when that program is a service or runs in a text login.
- The freeze guard no longer ends a whole application scope that has control groups inside it, because it checks only the processes of the scope itself.
- Turning on the freeze guard's dry run, or protecting an application, now also prevents the kill of an action that has already begun. A pause no longer waits for the disk.
- Protecting a link, such as `/usr/bin/app`, now protects the program that it leads to. `nerocore protect` says when the file is a script or missing, because the program that a script starts is not protected.
- The freeze guard and rules never end screen lockers and more compositors.
- If one of its threads fails, the daemon now ends with an error, and systemd restarts the service. Before, the status went on saying that the freeze guard was on.
- The daemon no longer ends when it runs out of open files or kernel memory while a client connects.
- Clients that send slowly can no longer keep others from pausing automation.
- The daemon no longer prints lines of a damaged settings file, which could put the paths of your programs into the system journal.
- `nerocore doctor`, `nerocore guard show` and the Automation page now say how many of your running apps the freeze guard could end, and name those out of its reach. On GNOME these are for example Files, Text Editor and GNOME Terminal, and on KDE Plasma Konsole and apps that start at login. Before, `doctor` said nothing about it.
- The freeze guard and recovery rules now also work with apps that KDE Plasma 6 starts from its menu. Plasma starts them as services, so until now NeroCore could end none of them. Every protection applies as before. See [app services of KDE Plasma](docs/recovery.md#app-services-of-kde-plasma).
- The freeze guard is no longer shown as ready while no process runs that it could end.
- The freeze guard no longer ends one app after another when a program that it may not end takes the freed memory each time, such as a system service. It stops after the first app and names that program.
- During a shortage, the Dashboard no longer suggests to close a part of the desktop, such as plasmashell. A new window no longer reaches under the panel of KDE Plasma on small screens.
- Fixed a rule with `track_children` making recovery refuse every app on desktops with systemd, whether or not the app belonged to that rule.
- Fixed the tray icon missing after login when the panel starts later than NeroCore, for example Waybar or the icon extension of GNOME. The icon also comes back when the panel restarts.
- Fixed app names that were cut after 15 letters, such as `gnome-calculato`, in lists, messages and incident records.
- Unsaved settings can no longer be missed. A bar with **Save changes** and **Discard** stays in sight on every page while there are any, and closing the window asks first.
- **Starting monitoring…** and similar messages now go away by themselves when monitoring runs. If it does not start, the app says why.
- Desktop messages now have NeroCore's icon and belong to its menu entry, so desktops such as GNOME can list NeroCore in their notification settings.
- Fixed memory warnings naming the wrong programs. They used a process scan of up to 30 seconds ago and the size of single processes. They now start a new scan and name whole apps, first the one that grew the most.

## 0.2.0 — 2026-12-22

See where all your memory is and what each app really uses.
Stop the running daemon before updating. Settings and history are kept.

- Added `nerocore memory`, which explains where all RAM is, including memory that no process shows, such as files in RAM, compressed swap and graphics drivers. Linux only. See the [definitions](docs/architecture.md#memory-breakdown).
- Added `nerocore apps`, which shows how much RAM each app uses with shared memory counted once, and its file cache, swap and number of processes. Programs that Linux does not measure as an app are shown as estimates. See [how apps are found](docs/architecture.md#memory-per-app).
- `nerocore doctor` and the Automation page now show whether systemd-oomd, earlyoom or nohang also runs, and how many processes Linux itself ended because memory ran out. When Linux ends more, NeroCore records the number and sends a notification, at most one per warning cooldown. See [other out-of-memory killers](docs/recovery.md#other-out-of-memory-killers).
- The CSV export has a new last column, `processes`.
- `nerocore processes --json` and `nerocore top --json` now include each process's swap and app, and the list of apps.
- Added **Where did my RAM go?** to the Dashboard. A bar and a list show the same groups as `nerocore memory`. Select a group for a plain explanation, and for files in RAM also the largest folders.
- **Group by application** on the Processes page is now on by default and groups by the same apps as `nerocore apps`, with their real memory, swap, CPU use and number of processes. Programs that Linux does not measure as an app are still grouped by path and marked with `~` as estimates. Groups can be selected and opened with the arrow keys.
- Added a Swap column to the Processes page.
- **Largest apps**, `nerocore apps` and the incident records now include programs of the system and of other users. Before, a system service that filled the memory was missing.
- **Largest apps** replaces **Top memory consumers** on the Dashboard. It shows whole apps instead of single processes. **Where did my RAM go?** is now higher up on the page.
- Fixed names in that Dashboard card being centred, sorting by name starting with Z, and a `?` in the explanation of a pressure change. The explanation now says "Normal to Elevated" in the app and in `nerocore pressure`.

## 0.1.1 — 2026-12-22

Reliability fixes. Stop the running daemon before updating. Settings and history are kept.

- Fixed false High and Critical warnings while plenty of RAM was free. Short memory stalls, such as reading back swapped data, now reach only Elevated unless headroom is limited. See the [pressure algorithm](docs/pressure.md#levels).
- An installed daemon on Linux now runs as a systemd user service. systemd restarts it after a crash, and closing the terminal or launcher that started it no longer ends it. A daemon you stop stays stopped. Without systemd, with custom XDG folders and in development builds, it still starts directly. `nerocore doctor` shows which one is in use.
- Fixed protection being lost when a protected program is upgraded while it runs. The freeze guard could end it, and rule-based recovery could act on its children despite `track_children`. Budgets now count such a program too.
- Fixed a long memory shortage filling the recovery audit with a repeated decision every second, which pushed out records of real actions.
- Fixed the desktop app listing a program that was upgraded while it runs as a second application and hiding its budget rule. It no longer offers to close or terminate such a program, because the daemon always refuses. Protecting it or creating a rule for it now works.
- Fixed the freeze guard giving up after an action that helped but left memory low. It can now end another application, within its action limit. It still stops until memory recovers if the application did not end or usable memory rose by less than 64 MiB, and the notification says which.
- Fixed the experimental macOS daemon failing requests that had not fully arrived when it accepted the connection.

## 0.1.0 — 2026-12-21

First public release candidate. Linux x86_64 is tested natively. Windows and macOS adapters are experimental and have passed cross-target checks only. See [platform support](docs/platforms.md).

### Monitoring and pressure

- Per-user daemon that samples system memory every two seconds and scans processes every 15 seconds, with optional native PSI triggers for earlier updates.
- Five-level pressure classification with confidence, explanations and suggested responses, based on RAM, swap, faults and PSI stall evidence. See the [pressure algorithm](docs/pressure.md).
- Time-based RAM and commit exhaustion forecasts and process growth scores over configurable windows.
- Desktop warnings over D-Bus, a capped local observation history and a separate warning audit.

### Policies and recovery

- Executable rules, protected groups, advisory memory budgets and opt-in cgroup v2 limit enforcement with readback.
- Recovery planning with dry run, cooperative release, pause, close and terminate steps. Automation starts disabled with dry run enabled, and termination needs separate opt-in.
- A separate recovery audit of every attempt and the next observed headroom.
- An optional Linux freeze guard, off by default, that closes or kills the user's largest eligible application when memory is nearly exhausted. It keeps its code in RAM, samples faster near its threshold and ends whole single-program scopes with `cgroup.kill` and `process_mrelease`. See [recovery safety](docs/recovery.md#freeze-guard) and the [guest test results](docs/validation.md#freeze-guard-under-real-memory-pressure).

### Clients

- `nerocore` CLI for status, live monitoring, pressure, history, process rankings, diagnostics, rules, protection, recovery, budgets, automation, audit and guard settings, with JSON output.
- egui desktop app with Dashboard, Processes, Automation, History and Settings pages, light and dark themes, keyboard navigation and history export to CSV or JSON.
- A lightweight `nerocore-agent` tray process with a pressure gauge, status tooltip, confirmed controls and an emergency hotkey on X11.
- A NeroCore sealing-circle icon for the application menu, window, sidebar and tray. The tray ring still fills with RAM use and takes the pressure colour.
- On hybrid-GPU Linux laptops, the dashboard loads only Mesa's graphics driver when Mesa drives every display (`[ui] gpu_drivers = "all"` turns this off).

### Packaging

- Reproducible Linux release archive with per-user install and uninstall scripts, an application menu entry, build information and third-party license notices. See `packaging/linux/build.sh`.
