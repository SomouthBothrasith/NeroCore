# Configuration

NeroCore needs no configuration file. Without one it monitors and warns only. Run `nerocore config show` to print the effective settings and `nerocore config validate` after editing.

| Platform | Path |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/nerocore/config.toml`, by default `~/.config/nerocore/config.toml` |
| Windows, experimental | `%APPDATA%\NeroCore\nerocore\config\config.toml` |
| macOS, experimental | `~/Library/Application Support/org.NeroCore.nerocore/config.toml` |

Unknown keys, out-of-range values and files over 64 KiB are rejected. A rejected file stays on disk untouched. The daemon then runs with the safe defaults below and `status`, `doctor` and the dashboard report the fallback. Rules, protection and automation switches changed through the CLI or dashboard apply immediately. Other changes apply when the daemon restarts. Saving through NeroCore rewrites the file and drops comments.

## Defaults and limits

```toml
version = 1                      # without it, [automation] and [policy] are ignored

[monitor]
normal_interval_ms = 2000        # 100..60000, each level ≤ the one before
elevated_interval_ms = 1000
high_interval_ms = 500
critical_interval_ms = 250
emergency_interval_ms = 250
process_interval_ms = 15000      # 1000..300000 and longer than critical

[pressure]
elevated_percent = 75            # strictly increasing, at most 100
high_percent = 85
critical_percent = 92            # also sets the critical reserve
emergency_percent = 97
hysteresis_percent = 5           # 1..elevated_percent − 1
sustain_ms = 2000                # 100..60000
recovery_seconds = 5             # 1..300

[growth]
windows_minutes = [1, 5, 15, 30, 60]   # increasing subset of these values
minimum_growth_mib = 32                # 1..1048576

[automation]
enabled = false                  # live recovery needs enabled = true …
dry_run = true                   # … and dry_run = false …
paused = false                   # … and an unpaused daemon
allow_termination = false        # global switch for the termination step
grace_seconds = 15               # 1..3600 after a delivered warning
cooldown_seconds = 60            # 1..86400 between actions under one rule
max_actions = 3                  # 1..32 actions …
window_seconds = 300             # … per 1..86400 seconds

[guard]                          # freeze guard, see recovery.md
enabled = false                  # turning it on needs confirmation
dry_run = false                  # true records decisions and ends nothing
term_percent = 4                 # 2..20: ask to close below this share of RAM available …
kill_percent = 2                 # … and kill below this lower share
swap_percent = 10                # 1..100: only when free swap is at or below this share; 100 ignores swap
term_wait_seconds = 5            # 1..60 between the close request and the kill
max_actions = 3                  # 1..32 applications ended …
window_seconds = 600             # … per 60..86400 seconds

[notifications]
enabled = true                   # disabling also blocks pressure-based recovery
cooldown_seconds = 120           # 10..86400

[history]
enabled = true
retention_days = 7               # 1..3650
max_storage_mb = 50              # 1..10240

[ui]
theme = "dark"                   # or "light"
low_resource = false
start_minimized = false
close_to_tray = true
tray = true
launch_at_login = false
hotkey = ""                      # for example "Ctrl+Alt+M"; empty disables
gpu_drivers = "display"          # or "all"; see below

[policy]
protected = []                   # absolute executable paths that are never touched
```

The freeze guard's thresholds are shares of total RAM, kept between 128 MiB and 1 GiB for the close request and between 64 and 512 MiB for the kill. On a 16 GiB computer the defaults are 655 MiB and 328 MiB. While the guard is on, `term_percent` must be below the free memory left at Critical pressure, `100 - critical_percent`, so that the guard acts only after the Critical warning. Turning the guard on, turning off its dry run, raising a threshold or the allowance, and shortening the wait or the window need confirmation. `nerocore guard show` and `nerocore doctor` print the thresholds for this computer.

`gpu_drivers` applies to the Linux dashboard. With `"display"`, the dashboard loads only Mesa's OpenGL driver when every connected display is on an Intel or AMD GPU that Mesa drives and NVIDIA kernel modesetting is on (or no NVIDIA GPU is present). This keeps the NVIDIA driver, about 40 MiB, out of the dashboard on hybrid-GPU laptops. Setting a GPU or vendor yourself with `DRI_PRIME`, `__NV_PRIME_RENDER_OFFLOAD`, `__GLX_VENDOR_LIBRARY_NAME` or the `__EGL_VENDOR_LIBRARY_*` variables always takes precedence. `"all"` loads every installed driver. The setting applies the next time the window opens.

## Rules

Each `[[policy.rules]]` entry describes one application or an explicit group of executables. Paths must be absolute. A path approval also covers future binaries at that path, so avoid approving shared interpreters, shells or launchers.

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | required | Unique name, also used for a budget scope `nerocore-NAME.scope` |
| `executables` | required | One or more absolute paths |
| `soft_mib`, `hard_mib` | none | Advisory warning and recovery thresholds for resident memory |
| `warn` | true | Send budget warnings |
| `protected` | false | Never act on matching processes. Protection always wins. |
| `disposable` | false | Required for pause and termination |
| `track_children` | false | Add same-user descendants to usage and inherited protection, never to actions |
| `disabled_until` | 0 | Unix time until which the rule is inactive |
| `actions` | [] | Approved steps: `release`, `pause`, `close`, `terminate`, `enforce` |
| `scope` | none | Existing systemd scope for `enforce` on Linux |
| `accept_limit_risk` | false | Required with `enforce` |

```toml
[[policy.rules]]
name = "renderer"
executables = ["/opt/renderer/bin/renderer"]
soft_mib = 2048
track_children = true
```

The equivalent command is `nerocore rules add --name renderer --exe /opt/renderer/bin/renderer --soft-mib 2048 --track-children`. See [Recovery safety](recovery.md) before adding actions.
