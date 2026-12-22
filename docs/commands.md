# Commands

`nerocore --help` lists all commands. Those for rules, recovery and the freeze guard are in [recovery safety](recovery.md#rules-and-commands).

| Command | Behavior |
| --- | --- |
| `status`, `monitor` | Read one snapshot or stream system updates. Up to four streams can run at once, including the tray. After a daemon restart, run monitor again. |
| `pressure` | Show the level, confidence, explanation, suggested response, forecasts, fastest growers and largest residents. |
| `memory` | Explain where all RAM is, in groups that add up to the total: apps, file cache, files in RAM, kernel, compressed swap, free and other. Linux only. See the [definitions](architecture.md#memory-breakdown). |
| `history` | Read the latest 256 retained observations and events. Timestamps are Unix seconds. |
| `processes`, `top --limit 10` | Show the latest scan or rank by resident memory. CPU and RSS growth need two scans of the same identity. Growth scores flag candidates for investigation. |
| `run --limit 8G -- COMMAND` | Run a command with a memory limit. See [below](#run-a-big-job-with-a-memory-limit). Linux only. |
| `incidents`, `incidents show ID` | Explain [recorded memory shortages](history.md#incident-records) in local time, with or without a running daemon. `--hide-names` replaces app names with numbers. |
| `incidents delete` | Delete all [incident records](history.md#incident-records), with or without a running daemon. Asks for confirmation. |
| `daemon start`, `daemon stop`, `daemon restart` | Manage the current user's daemon. |
| `config show`, `config validate` | Print effective file settings or validate the local TOML file. |
| `doctor` | Show paths, daemon connectivity, whether the daemon runs as a service, native event support, collection health, a second installed copy and other out-of-memory killers. |
| `doctor --report` | Print a [text for a public bug report](desktop.md#diagnostics-for-a-bug-report), without names of people, computers, apps, files and folders. The exit code is 0 also when something is wrong. |

Use `--json` for structured output, including `nerocore --json processes`. Monitor writes one JSON object per line. Sizes are bytes, CPU values are basis points and missing measurements carry a reason. Exit codes are 0 for success, 1 for operational or validation failure, 2 for argument errors, 3 for unavailable or lost live connections and 4 for declined confirmation. `run` returns the exit code of its command instead.

## Run a big job with a memory limit

```sh
nerocore run --limit 8G -- make -j12
nerocore run --limit 4G --name rust -- cargo build --release
```

The job cannot use more than the limit, so it cannot fill the RAM alone. 1G is 1024M. If it reaches the limit, Linux ends a process in it and systemd stops the rest, and unsaved work in the job is lost. The job cannot use swap. If the limit cannot be set, the command does not run. The daemon is not needed.

The exit code is that of the command, or 128 plus the signal that ended it. 125 means that NeroCore failed, 126 that the command cannot be run and 127 that it was not found. See [the details](recovery.md#run-a-command-with-a-memory-limit).
