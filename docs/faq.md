# Questions and answers

## Why is my RAM full?

Often it is not. The large sentence on the Dashboard tells you whether your computer is fine.

Linux uses free RAM to keep copies of files, because reading them from RAM is much faster than from the disk. This is the **file cache**. When an app needs the RAM, Linux gives it back at once.

So look at what is **available**, not at **Free**. If plenty is available, everything is fine. If little is available, look at **Largest apps** on the Dashboard, or run `nerocore apps`.

## Why is "Available" 7.5 GB, but "Free" only 1.8 GB?

Both are right. **Free** is RAM that nobody uses right now. **Available** is what your apps can still get:

> Available = free RAM + file cache and other memory that Linux gives back at once

For example, 1.8 GB free and 5.7 GB of cache make 7.5 GB available. **All parts** below **Where did my RAM go?** on the Dashboard shows this. The rows under **Available** add up to the memory that is available for your apps, which the Dashboard also names below the large sentence. The rows under **In use** add up to the rest.

One row is called **Kept by Linux**. It is cache and free RAM that Linux needs for itself, so it counts as in use.

## Why is there no button to free RAM?

Because it would not help you. Such a button can only throw away the file cache, which Linux gives back anyway when it is needed. Afterwards your computer must read the files from the disk again and is slower. Or the button moves apps to swap, which makes the apps slower.

These things do help:

- Close an app that you do not need. **Largest apps** shows the biggest ones. Click one to see it on the Processes page.
- Give a big app or job a limit with **Open app with limit…** or `nerocore run --limit 8G -- COMMAND`.
- Delete large files in `/tmp`. On many systems, this folder is in RAM. Select **All parts** and then **Files in RAM and shared memory** on the Dashboard to see how much it uses.

## Did NeroCore close my app?

Not unless you allowed it. NeroCore closes apps only if you turned on the freeze guard or automatic recovery, or if you asked for it yourself. All of this is off at first. To see whether NeroCore can close anything right now, look at the lock at the top of every page. The Automation page says exactly what, and **Pause automation** stops it.

To check what happened:

- **What NeroCore did** on the Dashboard, or `nerocore audit`, lists what NeroCore did.
- The message "Linux ended a program" means that Linux did it, not NeroCore. Linux does this when memory runs out.
- An app or job that you started with a memory limit can be ended by Linux when it reaches that limit.
- Other tools, such as systemd-oomd and earlyoom, can close apps too. `nerocore doctor` shows which ones run.

If you turned on [incident records](history.md#incident-records) before, **What happened?** on the History page can tell more. An app can also crash for a reason that has nothing to do with memory.

## My computer froze. What can I do?

1. Turn on **Record what happens during memory shortages** in Settings, under **History and records**. After the next freeze, **What happened?** on the History page shows which app grew the most.
2. Start the app that uses too much with a [memory limit](desktop.md#open-an-app-with-a-limit).
3. If it still happens, read about the [freeze guard](recovery.md#freeze-guard). It closes your largest app before memory runs out completely, and unsaved work in that app is lost. It is off by default.

NeroCore cannot prevent every freeze. Some freezes have nothing to do with memory.

## What happens to my data?

It stays on your computer. NeroCore has no account and no online service, and it sends nothing. Only programs of your own user can ask the monitoring service.

| What | Where | Names in it? |
| --- | --- | --- |
| Settings | `~/.config/nerocore` | Yes, the apps in your rules and your protected apps |
| History, for 7 days: times, sizes, process numbers | `~/.local/state/nerocore/history` | No |
| Lists of warnings and of actions | `~/.local/state/nerocore/logs` | No |
| Incident records, for 30 days. Off by default | `~/.local/state/nerocore/incidents` | Yes, names of apps, but no paths or window titles |

A desktop warning can show the names of up to three apps. You can turn off history and records in Settings, under **History and records**, and warnings under **Warnings**. `nerocore incidents delete` deletes the records. To delete everything, see [remove](install.md#remove).

## Why is the freeze guard unavailable?

The freeze guard must know which processes belong to an app, so that it never ends a part of your desktop. For this, the desktop must start each app in its own "scope" of systemd, or as an app service like KDE Plasma. `nerocore doctor` shows the reason:

- **No open app runs in its own scope or app service.** Either no app is open, or your desktop starts them in another way. See the next question.
- **cgroup v2 is missing.** Your Linux is old or uses old settings. The freeze guard cannot work there.
- **It is not Linux.** The freeze guard is for Linux only.

Everything else in NeroCore still works. You can also limit a single app or job, see [commands](commands.md#run-a-big-job-with-a-memory-limit).

## Which of my apps can the freeze guard end?

`nerocore guard show` and the Automation page count the apps from your menu that run now, and name those that are out of its reach. Some, such as Calendar, can run without a window. This depends on how your desktop starts an app:

- **GNOME** starts most apps from its menu in their own scope. It does not do this for Files, and on Ubuntu not for Text Editor. GNOME Terminal and everything that runs in its tabs are out of reach, too. In Ubuntu's own Terminal, only the window is, and the guard can end what runs in a tab.
- **KDE Plasma** 6 starts each app from its menu as a service with a random name, which the guard recognizes. It does not reach Konsole, with everything that runs in its tabs, or apps that start by themselves at login.
- **Other desktops** need an app launcher that creates a scope for each app.

If one of the other apps fills the memory, the guard can end the largest app that it reaches, although that app is not the cause. If the other program then takes the freed memory, the guard stops and tells you its name, so that you do not lose one app after another.

## Why do some apps have a `~`?

Then the size is an estimate. Linux does not measure this app as a whole, so NeroCore adds up its processes, and memory that they share counts more than once. The real size is usually smaller.

## The app says "NeroCore was updated". What now?

The old version still runs in the background. Select **Restart monitoring**, or run `nerocore-gui --quit; nerocore daemon restart`. Your settings and history are kept. See [update](install.md#update).

## How do I report a problem?

1. Open **Settings** in the desktop app, then **Help and about**, and select **Copy diagnostics…**, or run `nerocore doctor --report`.
2. Read the text. It leaves out names of people, computers, apps, files and folders. Nothing is sent by NeroCore.
3. Open a [new issue](https://github.com/SomouthBothrasith/NeroCore/issues/new/choose), paste the text and describe what happened.

Issues are public. Do not post the output of `nerocore doctor` without `--report`, because it can contain your user name. See [what is in the diagnostics](desktop.md#diagnostics-for-a-bug-report).
