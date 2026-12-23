# Desktop app and tray

Open **NeroCore** from the application menu, or start it in a terminal:

```sh
nerocore-gui            # open the dashboard
nerocore-gui --history  # open History in a new or existing window
nerocore-gui --tray     # tray icon and hotkey only, no window
nerocore-gui --login    # what "Launch at login" runs
nerocore-gui --run-recovery
nerocore-gui --quit     # close the dashboard and tray, monitoring continues
```

## The first screen

A new user sees a short welcome screen once. It says what NeroCore does and that it closes nothing by itself. It can start monitoring, and it has two switches that are off:

- **Start NeroCore when I log in**, the same as **Launch at login** in Settings.
- **Record what happens when memory runs out**, the same as [incident records](history.md#incident-records). You are asked to confirm it, because the records contain app names.

It never turns on automatic recovery or the freeze guard. **Skip** or Esc changes nothing. The screen is not shown to people who already have a settings file, for example from an older version. **Show the welcome screen** in Settings, under **Help and about**, opens it again. That it was seen is an empty file, `~/.local/state/nerocore/welcome-seen`.

## Pages and keys

| Page | What it answers |
| --- | --- |
| Dashboard | Is my computer fine? What uses my memory? Do I have to do something? |
| Processes | Which app uses the most, and what can I do about one process? |
| Automation | Can NeroCore close anything right now, and what? Which apps are protected? |
| History | What happened, and when was memory low? |
| Settings | Six groups: General, Warnings, History and records, Performance, Backup and reset, Help and about |

Ctrl+1 to Ctrl+5 switch pages, F5 refreshes, Tab moves between controls, and Space or Enter uses one. The arrow keys move the selection on the Processes page. With **Group by application**, the Right key opens the selected app and the Left key closes it in the list.

### The answer on the Dashboard

The large sentence says how your computer is. The gauge above it shows how much of the RAM is in use. Both stay in sight while you scroll the rest. In a narrow window, they are above the rest instead of beside it.

| Level of [pressure](pressure.md) | The sentence | Sign | The gauge |
| --- | --- | --- | --- |
| Normal | Your computer is fine. | A tick | A thin, light ring |
| Elevated | Memory is busy, but there is still room. | An "i" | A thin, yellow ring |
| High | Memory is running low. | A triangle | A wider, amber ring |
| Critical | Memory is almost full. | An octagon | The ring is in 24 parts and the star is filled |
| Emergency | There is almost no memory left. | A siren | The ring is in 12 wide parts, and only the filled star is left inside |

The words, the sign and the shape of the gauge say everything that the colour says. The red of the seal and of buttons is only the colour of the app and does not mean danger. When monitoring does not run, the gauge is grey, and the sentence says that NeroCore is not watching.

From High on, the page also says what to do and names the largest app. **Show** opens that app on the Processes page. It closes nothing.

**Details** at the bottom of the page has every exact figure with a short explanation: pressure and its confidence, RAM, swap, growth, the forecasts, and the state of monitoring.

**Where did my RAM go?** shows a bar with three parts: apps, what else is in use, and what is available. **All parts** opens the groups of `nerocore memory` as a list, and gives each its own colour in the bar. Click a group, or press Enter on it, for an explanation. Files in RAM also list their largest folders, whose paths can contain your user name. The figures are requested only while the Dashboard is open and the window is not minimized, at most every 5 seconds, or every 15 in low-resource mode. Linux only.

### Apps and processes

**Group by application** on the Processes page and **Largest apps** on the Dashboard use the totals of `nerocore apps`. App memory counts shared memory once and leaves out file cache, which the details of an app show separately. A `~` marks an estimate, where the memory of all processes is added up. An app is named after its largest program, so the name can change. Its systemd unit is in the details. Programs of the system and of other users are listed too, under their names.

The list shows memory, share of RAM and CPU. **All columns** adds PID, swap, growth, budget and protection as far as there is room. All of them are also in the details of a process.

Actions are offered only for a single process, never for a whole app. To protect an app, select it, select one of its processes and then **Protect application**. Or choose it under **Protected applications** on the Automation page and save. Protection is for the program, so it covers all of its processes.

### Can NeroCore close anything?

The lock at the top of every page says it in a few words, for example **Closes no apps**. Click it for the Automation page. The answer there says what can be closed and when, and stays in sight beside the switches. **Pause automation** there stops all of it at once.

### Unsaved changes

Changes in Settings and Automation apply only after **Save changes**. Until then, a bar at the bottom of every page says that they are not saved, also while you look at other pages. If you close the window with unsaved changes, NeroCore asks first, also after `nerocore-gui --quit`. Every setting is saved by the daemon, which validates it and rejects edits based on outdated settings. Changes that make recovery more likely or more disruptive need confirmation. Rules, protection and automation switches apply immediately. Changes to measuring, warnings and history apply after monitoring restarts, for which these groups of Settings have a button.

### Colours

NeroCore has a dark look, black with crimson, and a light one, paper with ink and the same crimson. Switch at the bottom left, or under **General** in Settings. A crimson field is what is selected, a switch that is on, or the main button.

## Open an app with a limit

**Open app with limit…**, at the top of every page, opens an installed app that may use only a part of the RAM. Choose the app and set the limit with a button such as **4 GiB** or with the slider, which shows how much RAM is available. If the app reaches the limit, Linux may close it and unsaved work may be lost. Some apps, such as Chrome and Flatpak apps, leave the limit when they start. NeroCore checks this and tells you. Linux only. See [the details](recovery.md#open-an-app-with-a-memory-limit).

## Tray

The tray runs as a separate lightweight process with no window or GPU context. It shows a pressure gauge, a RAM tooltip and a menu: open the dashboard, memory status, pause or resume automation, run the configured recovery, stop or start monitoring and quit the desktop. Resume, recovery and stop sit behind a confirmation submenu. Closing the dashboard window always ends its process and releases the renderer. With **Keep the tray running when this window closes** off, it also ends the tray. Monitoring continues in the daemon either way. The tray needs a StatusNotifierItem host, such as KDE Plasma, waybar or a GNOME AppIndicator extension. If the panel starts later than the tray, as often at login, or restarts, the icon appears as soon as the panel is ready. Without a host, the rest still works, and **Desktop agent** in Settings says "waiting for a panel that shows tray icons".

## Graphics drivers

On Linux computers with an Intel or AMD GPU and an NVIDIA GPU, the dashboard loads only Mesa's graphics driver when Mesa drives every display, which saves about 40 MiB. It restarts itself once at launch to do this. NVIDIA still loads when it drives a display, when you request it with `DRI_PRIME`, `__NV_PRIME_RENDER_OFFLOAD`, `__GLX_VENDOR_LIBRARY_NAME` or the `__EGL_VENDOR_LIBRARY_*` variables, or when **Load only the display GPU's driver** in Settings, under **Performance**, is off (`gpu_drivers = "all"`). If the window cannot start this way, the dashboard retries with every driver.

## Hotkey and export

The emergency hotkey and the tray's **Run configured recovery** send one request to the daemon. It runs the saved policy immediately and applies every automatic check, including disable, pause, dry run, protection, a confident shortage and the warning grace period. Global hotkeys work on X11 only. On Wayland, bind `nerocore-gui --run-recovery` to a shortcut in your compositor. History exports write CSV or JSON with timestamps, levels, measurements and optional process IDs, and never overwrite an existing file. See [validation](validation.md#resource-use) for desktop memory and CPU measurements.

## Diagnostics for a bug report

**Copy diagnostics…** in Settings, under **Help and about**, shows a text about NeroCore and this computer. You can read all of it before you copy it, and nothing is sent anywhere. `nerocore doctor --report` prints the same text.

| In the text | Not in the text |
| --- | --- |
| Version of NeroCore, the distribution and the kernel. Kind of desktop and session | User name, computer name, the rest of a kernel or distribution name |
| Whether NeroCore is in a usual folder, and which folder variables are changed | Any path that is not a standard one |
| Whether monitoring runs, how old its readings are and which errors there are | Error messages. A fixed sentence says what kind of error it is |
| Sizes of RAM and swap, pressure, number of processes, other tools that close apps | Names of apps, processes and systemd units |
| Settings that are numbers or switches. Number of rules, protected apps and incident records | Names and paths in rules and protected apps, and the hotkey |

NeroCore does not search a text for names and remove them. The report is made only of fixed words and numbers, so a name cannot get into it. An unusual distribution or desktop is only called "another". The rules are in [`diagnostics.rs`](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/diagnostics.rs).
