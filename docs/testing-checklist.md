# Testing checklist

Thank you for testing NeroCore. This takes about 15 minutes. You do not need to be a programmer, and simple English is fine.

**Is this safe?** NeroCore closes nothing by itself, and this list does not turn that on. Please do **not** turn on the freeze guard or automatic recovery for this test. Step 5 starts one very small job that Linux stops on purpose. Save your work first anyway, as with every test version.

For each step, write **OK**, or what you saw instead. You can copy the table at the end.

## 1. Install

Install the file for your system as in [Install](install.md#install-on-linux). Then open a terminal and run:

```sh
nerocore --version
```

You should see `nerocore` and the version you installed.

- If the command is not found after you used the archive, use `~/.local/bin/nerocore` instead, here and in all later steps.
- These messages are harmless: `apt` can say "couldn't be accessed by user '_apt'", and `dnf` "skipped OpenPGP checks".
- If you had the archive before and now install a package, first [remove the archive copy](install.md#use-only-one-copy). Otherwise your terminal can still start the old one.

## 2. Open it

Open **NeroCore** from your application menu.

- The first time, you see **Welcome to NeroCore**.
- Select **Start monitoring**. After a few seconds it says **Monitoring is running.**
- Select **Start using NeroCore** at the bottom. You see the Dashboard, and **Connected** at the bottom left. On a small screen, a panel can cover the lowest part of the window. Make the window full size then.
- Read the large sentence below the gauge, for example **Your computer is fine.** Is it true? Is it clear what you have to do?

If you used NeroCore before, you may see the Dashboard at once. That is also OK.

## 3. The memory view

Look at **Where did my RAM go?** on the Dashboard.

- **Available** is about the same as the memory that is available below the large sentence.
- **Apps**, **Other in use** and **Available** together are about as much RAM as your computer has.
- Select **All parts** and click a row. A short explanation opens. Is it easy to understand?

## 4. Your apps

Open two or three apps that you know, such as a browser and a text editor. Wait 20 seconds. Then open the **Processes** page.

- Your apps are in the list, one line for each app.
- Click one. Its size and its processes are shown beside the list, or below it in a small window.
- The names make sense to you. If a name is strange, tell us which app it is, if you do not mind.

## 5. Warnings on the desktop

This job tries to use 200 MB, but may use only 64 MB. Linux stops it after a moment. Copy the whole line into a terminal:

```sh
nerocore run --limit 64M -- sh -c 'head -c 200M /dev/zero | tail -c 200M >/dev/null'
```

- The terminal says that the job reached its limit, or most likely did.
- Within a few seconds, a desktop message from **NeroCore** appears: **Linux ended a program**.

Your desktop can show a message of its own first, such as **Application Stopped** on GNOME or **Memory Shortage Avoided** on KDE Plasma. This is normal, and your computer is not short of memory. Look closely, because NeroCore's message can be gone after five seconds. On GNOME you find it again in the list that opens when you click the clock. KDE Plasma does not keep it.

If there is none from NeroCore, check that "Do not disturb" is off, and wait two minutes before you try again.

## 6. Tray icon

Look for a small round NeroCore icon in your panel, near the clock. If there is none, open **Settings** and check that **System tray icon** is on. If you change it, select **Save changes** at the very bottom of the page.

- A right click on the icon opens a menu. On GNOME a normal click does this, too. On KDE Plasma a normal click opens the NeroCore window.
- GNOME has no place for such icons without an extension. Ubuntu has this extension from the start, Fedora and Debian do not. No icon is then normal. Write "GNOME, no icon".

## 7. Recovery does nothing without you

```sh
nerocore recover --dry-run
nerocore audit
```

The first command says **No matching processes in the latest scan.** The second one says **No observations yet.** This means that NeroCore has closed nothing. The app says the same: beside the lock at the top, you read **Closes no apps**.

## 8. Start at login

Turn on **Launch at login** in **Settings** and select **Save changes** at the very bottom of the page. Log out and log in again. Wait half a minute. If you had an icon in step 6, it is there again, and the NeroCore window may open. Then run:

```sh
nerocore status
nerocore doctor
```

- `nerocore status` shows your memory, so monitoring started by itself.
- `nerocore doctor` has a line that starts with **Service  yes**.
- `nerocore doctor` also counts your running apps under **Freeze guard**, and may name some that are **out of its reach**. Do you know these apps? Some can run without a window. The guard stays off.

## 9. A few normal days

Use your computer as always. We want to know above all:

- Did you get a warning although everything was fine?
- Was your computer slow or frozen, and NeroCore said nothing?
- Did anything close that should not have closed?

When a new test version comes, [update](install.md#update) and check that your settings are still there. If NeroCore says "NeroCore was updated", run `nerocore-gui --quit; nerocore daemon restart`.

## 10. Remove it, if you want

Follow [Remove](install.md#remove). Afterwards NeroCore is no longer in your application menu. Your settings and history stay until you delete them with the commands on that page.

## Tell us

Open an [issue](https://github.com/SomouthBothrasith/NeroCore/issues/new/choose) with this table and the text of `nerocore doctor --report`. **Issues are public.** The report leaves out names of people, apps, files and folders, but read it before you post it. Look at screenshots too, because they can show the names of your apps.

```text
| Step | OK, or what I saw |
| --- | --- |
| 1 Install | |
| 2 Open it | |
| 3 Memory view | |
| 4 Apps | |
| 5 Desktop message | |
| 6 Tray icon | |
| 7 Recovery | |
| 8 Start at login | |
| 9 After a few days | |
| 10 Remove | |
| Anything confusing? | |
```
