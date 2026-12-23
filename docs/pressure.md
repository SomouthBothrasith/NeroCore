# Memory pressure algorithm

NeroCore classifies pressure from available memory, paging activity, stalls and native OS signals. High utilization alone is never treated as an emergency, because file cache and reclaimable memory make a full-looking system normal. No pressure level authorizes a process action by itself. See [Recovery safety](recovery.md) for what must also be true.

Implementation: [classifier](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/pressure.rs), [forecast](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/prediction.rs), [growth scoring](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-engine/src/growth.rs), [scheduler](https://github.com/SomouthBothrasith/NeroCore/blob/main/crates/nerocore-daemon/src/monitor.rs).

## Inputs

Every sample carries a collection time. Missing values keep a reason, such as unsupported, permission denied, timed out or I/O error, and are never reported as zero. The classifier treats a sample older than twice the Normal interval (4 s by default) as stale. Recovery requires a sample no older than twice the interval of the current level.

| Signal | Linux source | Use |
| --- | --- | --- |
| Total and available RAM | `/proc/meminfo` MemTotal and MemAvailable | Utilization bands and the critical reserve |
| Swap traffic | `/proc/vmstat` pswpin and pswpout | Combined 4 MiB/s or more counts as swapping |
| Major faults | `/proc/vmstat` pgmajfault | 100/s or more counts as faulting |
| Pressure stall information | `/proc/pressure/memory` | `some` 10% or `full` 2% is a stall, `full` 10% is severe |
| Native events | PSI trigger, 100 ms of full stall in 2 s | Escalates immediately, within the limit for stalls below, and speeds up sampling |
| Commit headroom | CommitLimit minus Committed_AS in strict overcommit mode only | 256 MiB or less is critical |
| Growth rate | Least-squares slope of used RAM over the forecast window | 64 MiB/s or more is rapid growth |

Rates need two consecutive fresh samples. Counter resets, gaps longer than the staleness limit and clock regressions discard the previous sample.

## Levels

Utilization is `(total − available) / total`. The configured bands (75, 85, 92 and 97% by default) only suggest a level. Headroom decides it.

| Level | Reached when |
| --- | --- |
| Normal | No band reached and no stress signal |
| Elevated | The Elevated band is reached, or rapid growth, swapping or major faults are seen |
| High | The High band is reached with available RAM at most twice the critical reserve, a projected shortage within two minutes, sustained stalls, thrashing (swapping and faulting together), or a native warning |
| Critical | Available RAM within the critical reserve, commit headroom at most 256 MiB, a projected shortage within 30 seconds, severe full stalls, or a critical native event |
| Emergency | Available RAM at most half the reserve and either in the Emergency band or below 128 MiB, or commit exhausted, together with stalls, thrashing, a native event or rapid growth |

Stalls, thrashing and the PSI trigger reach only Elevated while plenty of RAM is left, which means utilization below the Elevated band and available RAM above twice the critical reserve. Programs then wait for swapped or cached data to be read back, and closing applications would not help. Elevated sends no warning. A native warning on Windows or macOS and a critical native event always count, because those systems judge their own headroom.

The critical reserve is `(100 − critical_percent)%` of RAM, clamped to 256 MiB–2 GiB and at most half of RAM. A 1 GiB machine therefore keeps an absolute floor, and a 128 GiB machine at 95% utilization with 6 GiB available stays Elevated.

## Hysteresis and confidence

- A higher level must persist for `pressure.sustain_ms` (2 s) before it is adopted. Native events and corroborated emergencies apply at once.
- A lower level must persist for `pressure.recovery_seconds` (5 s). Leaving a band requires falling `hysteresis_percent` (5 points) below its boundary, and leaving Critical requires 50% more than the reserve.
- Missing or stale evidence holds the previous level with Low confidence and cancels any pending change.
- Confidence is High when stall, fault and swap rates or a native signal corroborate the level, Moderate with RAM data only, and Low when RAM data is missing. Warnings, and therefore recovery, need Moderate or High.

## Forecasts

Independent least-squares fits over the last 30 seconds (at most 301 points) project when available RAM reaches the critical reserve and, under strict overcommit, when commit headroom runs out. A countdown needs at least five points over eight seconds, a decline of at least 256 KiB/s, a fit of R² ≥ 0.85 and a crossing within an hour. Gaps over ten seconds or changed limits start a new series. The fit percentage measures how steady the trend is, not the probability of exhaustion.

## Process growth

The scanner keeps up to 80 RSS points per process lifetime (PID plus creation time) for windows of 1, 5, 15, 30 and 60 minutes. Above `growth.minimum_growth_mib` (32 MiB) of net growth, a score adds 45 points for a sustained rise, 20 for continuous increases, 30 for a sudden jump, 15 for a fast rate and 15 for deviation from the earlier mean. A flat or falling last step clears the flag. Scores of 30 or more are reported as candidates to investigate. They do not establish a leak.

## Sampling cadence

System sampling runs every 2000, 1000, 500, 250 and 250 ms at Normal through Emergency. Process scans run every 15 s on a separate thread. The onset of a native stall requests one early scan and five seconds of fast sampling. After a pause such as sleep, sampling resumes without a catch-up burst.
