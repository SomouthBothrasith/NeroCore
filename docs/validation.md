# Validation and measurements

These results come from one Arch Linux x86_64 laptop (kernel 7.3, Intel display GPU with an NVIDIA GPU present, 15.4 GiB RAM) and from disposable KVM guests. They are observations, not guarantees. Process count, system load, GPU drivers and the desktop session all change the figures. See [CONTRIBUTING](../CONTRIBUTING.md#releases) for the measurement commands.

## Resource use

The [measurement driver](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-platform/examples/measure.rs) measured each release program concurrently with its daemon, using temporary state on a disk-backed filesystem. CPU is a percentage of one logical core. Writes are kernel-accounted bytes over the window.

| Release workload | Seconds | Mean / peak RSS (MiB) | CPU | Write bytes |
| --- | ---: | ---: | ---: | ---: |
| Daemon idle, guard off | 120.1 | 4.72 / 4.83 | 0.383% | 8,192 |
| Daemon with dashboard | 120.1 | 5.09 / 5.13 | 0.450% | 8,192 |
| GPU dashboard | 120.3 | 56.06 / 56.07 | 0.224% | 0 |
| Daemon with tray | 60.0 | 4.86 / 4.89 | 0.383% | 20,480 |
| Tray agent | 60.0 | 6.72 / 6.74 | 0.217% | 0 |

A process scan with the per-app totals took 18.9 ms of CPU for 440 processes and 26 app units, and 15.2 ms without them. With 2,002 processes in one unit it took 62.9 ms and 48.7 ms. These are means of 12-scan runs of the `measure` example's `scan` mode, on a laptop in use, on 2026-12-22.

With the freeze guard armed in dry run, the daemon locked about 3.5 MiB. Ten release-mode trials took 1.1–1.4 ms from Critical pressure to a mock recovery dispatch.

On 2026-12-23, the desktop app was measured before and after its new layout, for 120 seconds each and one after the other, with everything else the same. It needed 66.9 and 67.5 MiB of resident memory, of which 15.6 and 15.9 MiB were anonymous, and 0.18% and 0.23% of a core. Both drew one frame per second, which is when new figures arrive. The graphics driver took 41 MiB in both, more than in the table above.

The figures in the README are from 1.0.0 on 2026-12-23, on the same laptop. The first two rows are from the installed programs over 60 seconds in a normal session, with the desktop app closed. The others are from the measurement driver, with all three runs at the same time.

| 1.0.0 | Seconds | RSS (MiB) | CPU |
| --- | ---: | ---: | ---: |
| Installed daemon | 60 | 7.0 | 0.42% |
| Installed tray agent | 60 | 6.3 | 0.47% |
| Daemon idle, guard off | 120.1 | 5.5 | 0.391% |
| Daemon with dashboard | 120.1 | 5.6 | 0.508% |
| GPU dashboard | 120.3 | 66.7 | 0.258% |
| Tray agent | 60.0 | 6.3 | 0.267% |

Of the dashboard's memory, 39 MiB were the graphics driver. RSS also counts files that other programs share. Divided by the programs that use them, the dashboard needed 36 MiB.

### Incident records

Release daemons ran side by side for 300 seconds on btrfs on 2026-12-22. In two of them, `/proc/meminfo` was replaced with a file that showed 293 MiB available, so they reported Critical pressure while nothing was short of memory.

| Release workload | CPU | Write bytes | Record |
| --- | ---: | ---: | ---: |
| Critical pressure, recording off | 0.443% | 8,192 | none |
| Critical pressure, recording on | 0.457% | 2,363,392 | 27 KB |

That is about 28 MB written for each hour of a shortage, because every 5 seconds the file system also flushes its own data. With normal pressure, recording writes only when the kernel's kill count changes. After the figures were set back to normal, the record ended after a minute, and `journalctl` took 0.04 seconds of CPU. A record on a full 64 KiB file system started once space was free again and showed the gap.

### Dashboard by graphics driver

| Case | Resident | Goal |
| --- | ---: | ---: |
| Intel display, automatic driver choice | 55.64 MiB | <80 MB |
| Mesa driver only | 53.98 MiB | <55 MiB |
| Mesa driver only, anonymous memory | 14.81 MiB | <15 MiB |
| Software rendering (llvmpipe) | 113.99 MiB | Measured only |

Loading every graphics driver on the same laptop used about 101 MiB. A 20,000-row process table took about 0.2 ms per frame at 2.6 GHz. No single-GPU computer or NVIDIA-driven display was measured, and the dashboard runs used headless Cage rather than a full GNOME or KDE session.

## Freeze guard under real memory pressure

Each trial booted a fresh x86_64 guest with 1 GiB of RAM, two virtual CPUs and Linux 7.3 under QEMU with KVM. The swap runs attached a fresh 256 MiB virtio disk with zswap disabled. No guest had a network adapter, host disk or shared directory. The [runner](https://github.com/SomouthBothrasith/NeroCore/blob/main/tests/guard-vm/run.sh) builds an initramfs, checks host headroom and boots the guests one at a time. The workload binary checks the guest product name and kernel command line before doing any work.

The baseline guests relied on the Linux kernel's OOM killer alone. The guard guests ran the NeroCore release daemon as an unprivileged user with the freeze guard enabled. The guest creates real cgroup v2 scopes under the systemd user application path without running systemd or a desktop. A separate heartbeat runs as the same user in its own scope, and its executable is explicitly protected.

The [workload](https://github.com/SomouthBothrasith/NeroCore/blob/main/tests/guard-vm/bench.rs) touches each 4 KiB page in 2 MiB chunks. The spike has no intentional delay. The leak sleeps 12 ms between chunks. The multi-process case runs three instances of the same executable in one scope, each sleeping 36 ms. The outside case repeats the leak outside application scopes. These synthetic workloads accept SIGTERM.

Recovery runs from the first observed reading below 128 MiB available until at least 160 MiB is available and a worker has exited. The heartbeat sleeps 10 ms, recording the longest gap and counting gaps above 20 ms. Each row represents one boot. **TERM** and **KILL** are signals issued by the freeze guard. **Kernel** means the guest kernel's OOM killer ran, confirmed by `oom_kill` in `/proc/vmstat`.

| Swap | Workload | Service | Ended | Recovery ms | Max gap ms | Gaps >20 ms |
| --- | --- | --- | --- | ---: | ---: | ---: |
| no | spike | none | Kernel ×1 | 323 | 11.0 | 0 |
| no | spike | guard | TERM ×1 | 97 | 10.4 | 0 |
| no | leak | none | Kernel ×1 | 1,779 | 11.7 | 0 |
| no | leak | guard | TERM ×1 | 194 | 105.9 | 3 |
| no | multi | none | Kernel ×1 | 1,228 | 134.9 | 15 |
| no | multi | guard | TERM ×3 | 50 | 219.5 | 12 |
| no | outside | none | Kernel ×1 | 1,702 | 249.7 | 1 |
| no | outside | guard | Kernel ×1 | 1,918 | 87.8 | 2 |
| yes | spike | none | Kernel ×1 | 1,317 | 76.6 | 2 |
| yes | spike | guard | KILL ×1 | 1,071 | 47.9 | 2 |
| yes | leak | none | Kernel ×1 | 4,484 | 106.5 | 3 |
| yes | leak | guard | KILL ×1 | 3,969 | 112.9 | 5 |
| yes | multi | none | Kernel ×1 | 3,420 | 131.8 | 28 |
| yes | multi | guard | KILL ×3 | 3,071 | 108.3 | 25 |
| yes | outside | none | Kernel ×1 | 3,446 | 64.1 | 3 |
| yes | outside | guard | Kernel ×1 | 4,386 | 96.9 | 2 |

### Several actions in one shortage

This case checks that the guard goes on after an action that helped, and stops when enough memory is free. Seven applications of 220 MiB and a smaller one, each in its own scope, leave about 80 MiB available in a 2 GiB guest without swap. The guard then starts, with thresholds raised to 20% and 10% so that one application is not enough. It ran on 2026-12-22 with a build of 0.1.1.

| Daemon | Runs | Applications ended | Signals | Memory recovered | Max gap ms | Gaps >20 ms |
| --- | ---: | ---: | --- | --- | ---: | ---: |
| 0.1.0 | 1 | 1 | KILL | No | – | – |
| 0.1.1 | 3 | 2 each | KILL, then TERM | Yes | 123, 206, 172 | 29, 24, 29 |

The kernel's OOM killer never ran, and the protected heartbeat survived but ran late. In one run, the first 220 MiB application raised available memory by only 38 MiB at first, because Linux held another 193 MiB on per-CPU free lists. The guard therefore counts these lists after its first action.

### Desktop guests

These runs used full desktops in KVM guests with 4 CPUs and 4 GB of RAM on 2026-12-22 and 23, and development builds after 0.2.0. A program from the application menu filled the memory at about 250 MiB a second.

| Desktop | Case | Result |
| --- | --- | --- |
| Ubuntu 26.04, GNOME | One process, guard on, fast disk, systemd-oomd on or stopped | The guard closed it, 2 runs |
| Fedora 45, KDE Plasma | One process, guard on, systemd-oomd on or stopped | The guard closed or killed it, 2 runs |
| Fedora 45, KDE Plasma | Four processes of one program | All four closed together. Killed together when they ignored the request |
| Fedora 45, KDE Plasma | A protected program in the same service as the target | The target was killed, the protected program kept running |
| Fedora 45, KDE Plasma | One process that ignores the close request | The guard's kill came too late. The kernel ended the process, after all programs had stood still for 7 seconds |
| Fedora 45, KDE Plasma | Guard off, systemd-oomd on | The kernel ended the process |
| Fedora 45, KDE Plasma | The memory was taken by a system process, which the guard may not end | The guard ended three other applications, which did not help, and stopped at its limit of three actions. This is fixed, see below |

Apart from the last case, the desktop, the other applications and the daemon survived each run in which the guard acted. In one run after the guard had used up its three actions, the kernel ended the KDE desktop shell, which then started again.

### Memory taken by a program out of reach

A program of the system user took all memory above 100 MiB, also whatever became free. A small test program, Firefox, Dolphin and Kate were open. Same guests, 2026-12-23, systemd-oomd off on Fedora and on on Ubuntu.

| Desktop | Build | Runs | Ended by the guard |
| --- | --- | ---: | --- |
| Fedora 45, KDE Plasma | Before the change | 1 | Three applications within 4 seconds |
| Fedora 45, KDE Plasma | After it | 2 | One application each |
| Ubuntu 26.04, GNOME, without Dolphin and Kate | After it | 1 | One process. Every application stayed open |

In the runs after the change, `nerocore guard show` said that the program took most of the freed memory and that NeroCore may not end it. The guard then ended nothing more, although memory stayed short for another 20 to 60 seconds. An ordinary application that filled the memory was still ended, and the others stayed open.

### The freeze guard with slow swap

On Ubuntu with GNOME, the disk of the guest was limited, systemd-oomd was turned off and the guard was on. In both runs all programs stood still for most of the time until the limit was removed. The guard acted only then.

| Disk limit | Seconds recorded | Seconds with all programs stalled for more than half of the time | Available RAM meanwhile | Free swap meanwhile |
| --- | ---: | ---: | --- | --- |
| 30 MB/s, 400 operations a second | 240 | 204 | 217–396 MiB | 1371 to 310 MiB |
| 100 MB/s, 120 operations a second | 200 | 164 | 191–577 MiB | 1480 to 73 MiB |

The guard waits until available RAM is below 4%, here 135 MiB, and free swap is at or below 10%, here 205 MiB. Linux slowed all programs down before that. In the second run, swap was nearly full for about 100 seconds, but available RAM stayed above the limit. With systemd-oomd on, as by default, it ended a program after about 75 seconds in an earlier run. In another run it ended Firefox first and the program that filled the memory 16 seconds later.

### Findings

- The protected heartbeat exited normally in all 16 trials. Every recorded victim was a workload process. In the six eligible guard trials the kernel OOM counter stayed at zero. Both three-process applications ended as a unit.
- An instant spike is a race that the guard often loses. In reruns on 2026-12-22, 0.1.0 and 0.1.1 gave the same result: without swap the kernel's OOM killer acted first in all 8 boots of each, and with swap in 3 of 6 boots of each. The table shows single boots in which the guard won. The kernel ended the workload in the reruns, and the heartbeat survived. The guard helps with memory that fills over seconds, as in the leak and multi-process cases.
- The guard did not keep the heartbeat on time in every trial. Its longest observed gap was 219.5 ms. Even the unprotected baseline had gaps. These trials cannot establish that the guard prevents desktop freezes.
- The guard had no eligible victim when the load ran outside the user's scopes. It left the protected process alone and the kernel killed the allocator.
- With swap, the guest sometimes reported zero available memory while waiting for swap to fill, and NeroCore used SIGKILL. Multi-second recovery times include the wait for swap.

The defaults follow from these trials: close and kill shares of 4% and 2% with floors of 128 and 64 MiB, 10% free swap, a five-second close timeout and at most three actions in 600 seconds. The floors applied in these guests, so the trials do not validate the percentage scaling for larger machines. Raising the free-swap threshold to 25% gave no consistent heartbeat improvement. None of these boots tested a full graphical session, a process ignoring SIGTERM, zram, or a prolonged series of shortages. The guard remains off by default.

### Reproduce

Use an unprivileged Linux user with KVM access, a readable x86_64 kernel with virtio block and cgroup v2 built in, BusyBox with mount, mkswap, swapon and poweroff, QEMU, cpio and the Rust toolchain. The runner accepts paths in `KERNEL`, `BUSYBOX`, `QEMU`, `QEMU_DATA` and `QEMU_LIB`. Only run the host script. The init and workload executables are guest-only.

```sh
cargo build --workspace --release --locked
tests/guard-vm/run.sh
SWAP_PERCENT=25 SWAPS=yes JOBS='spike leak multi' MODES=guard tests/guard-vm/run.sh
```

Each boot has its own serial log in the printed directory under `target/`. The runner stops before starting a guest if the host has 4 GiB or less available. The 35-second host timeout bounds a guest that stalls.
