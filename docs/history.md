# Warnings, history and incident records

An unavailable countdown means the trend or limit does not support a reliable estimate. On Linux, only strict overcommit mode enables commit forecasting. A pressure level alone cannot trigger process control.

Desktop alerts require a running notification service on the session bus. They start at High pressure with sufficient confidence and name up to three apps: the one that grew the most in the last five minutes, if that was at least 128 MiB, and the largest ones. A `~` marks an [estimate](architecture.md#memory-per-app). The names come from a process scan that starts with the warning. If it takes longer than two seconds or misses programs, the message names no apps. Disable notifications to keep this information off the desktop. These settings can be added to a version 1 config.

```toml
version = 1

[growth]
windows_minutes = [1, 5, 15, 30, 60]
minimum_growth_mib = 32

[notifications]
enabled = true
cooldown_seconds = 120

[history]
enabled = true
retention_days = 7
max_storage_mb = 50
```

The daemon writes local event batches under the per-user state directory. The optional history contains timestamps, pressure levels, memory measurements, the number of processes that Linux ended because of memory and, for growth events, process identifiers and scores. Disabling history stops collecting and serving that archive and leaves existing files in place. A separate capped warning audit remains under `logs/audit`. Use `nerocore --json doctor` for paths. See the [pressure algorithm](pressure.md) for thresholds and limitations.

## Incident records

NeroCore can write down what happens during a memory shortage, so that it can be explained later, even after a freeze and a hard reset. This is off by default, because the records contain **the names of your largest and fastest growing apps**. Turn it on in the desktop app, under **Settings**, **History and records**, or with **Turn on recording** on the History page, which asks for confirmation, or with `enabled = true` under `[incidents]` in the configuration file.

```sh
nerocore incidents            # every recorded shortage in a few sentences
nerocore incidents show ID    # sizes, times and what was ended
```

A record reads like this: "Memory ran out at 14:32. firefox grew the most: 3.1 GiB in 4 minutes. The PC restarted before memory recovered." Growth shows a likely cause, not proof, and a freeze, a reset and a power cut look the same afterwards. **What happened?** on the History page shows the same with a chart. After a shortage that ended with a restart or a crash, NeroCore sends one notification without app names and shows one card on the Dashboard. **Copy report** makes a text for a bug report and hides app names unless you choose otherwise.

The records stay on this computer in `~/.local/state/nerocore/incidents`, for at most 30 days, 20 records and 5 MiB. They never contain paths, command lines or window titles. Turning the setting off stops recording at once and keeps existing records until they expire. To delete them now:

```sh
nerocore incidents delete
```

See [what is stored](configuration.md#defaults-and-limits) and the [file format](architecture.md#incident-records).
