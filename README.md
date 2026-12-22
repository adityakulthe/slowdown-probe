# slowdown-probe

Run it inside a Linux container. It measures for some seconds and says what slowed the container:
other work on the host, its own CPU limit, disk, hypervisor steal, or "cannot tell".

    slowdown-probe --window 10s          # plain text
    slowdown-probe --window 10s --json   # one JSON object
    PORT=8080 slowdown-probe --serve     # keeps measuring; GET / and GET /metrics

Example from a test below (shortened):

    VERDICT: this container's own CPU limit; others on the host may have added to it
      Paused by its own limit, summed over CPUs  10.01 s (100.1% of the window)
      CPU time used by others on them            14.99 s (149.9% of the window)

Start it **in the same container as your app**. As a separate service it only measures itself.
It uses about 2% of one CPU. The web page has no password: anyone who can reach it can read it.

## What it can and cannot tell

| Question | Signal | What the signal cannot show |
|---|---|---|
| Others on the host? | `cpu.pressure`: work waited and none of it ran on that CPU, minus limit pauses; checked against `/proc/stat` | Who the others are. It can be the host's own work. |
| Own CPU limit? | `cpu.stat` | - |
| A limit above the container? | `cpu.stat.local`, where the kernel has it | Whether that group holds other containers |
| Disk? | `io.pressure` | Why the disk was slow |
| Steal? | `/proc/stat` | A 0 can mean "none" or "not reported". It is never used as proof. |

- When the container's own threads wait for each other, it says so and does not blame a neighbour.
- A limit and a busy neighbour at the same time cannot always be separated. It then says "may have added".
- A small timed loop checks the counters. If it varies with no recorded wait, the answer is "cannot tell".
- Missing, hidden, reset or impossible numbers are shown as "not available", never as 0. Then "nothing found" becomes "cannot tell".
- Network, databases, locks and slow code are not measured.
- `/proc/pressure` is for the whole host, so it is not used.
- The thresholds (for example 5% of the window) are our judgement, not a standard. See `src/classify.rs`.

Kernel documentation: [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) (`cpu.stat`, `cpu.stat.local`),
[pressure](https://docs.kernel.org/accounting/psi.html), [CPU limits](https://docs.kernel.org/scheduler/sched-bwc.html),
[schedstat](https://docs.kernel.org/scheduler/sched-stats.html), [/proc/stat](https://docs.kernel.org/filesystems/proc.html).
The meaning of `full` in a container's `cpu.pressure` was read in the kernel source, `kernel/sched/psi.c`.

## Measured results

One virtual machine on a Mac: Linux 7.3.9 arm64, 4 virtual CPUs. The containers were made by hand from cgroups and
namespaces, not with Docker. The tested container had 2 CPUs. 10 s windows, 3 runs per case, commit `864ffe1`.
Raw output and the script with the cases are in `results/`.

| Case | Answer | Right? |
|---|---|---|
| No load | no slowdown seen | 3 of 3 |
| Busy neighbour, same CPUs (box busy / quiet / short jobs) | others on the host | 9 of 9 |
| Neighbour on other CPUs | no slowdown seen; once "cannot tell" | 2 of 3, **one false alarm** |
| Own limit, no neighbour | own CPU limit | 3 of 3 |
| Own limit and neighbour | 1 run: both. 2 runs: own limit, "others may have added" | **1 full, 2 unsure** |
| Own limit not reached, neighbour | others on the host | 3 of 3 |
| Limit above the container | limit above | 3 of 3 |
| Limit above and neighbour | others 3 times, the limit once (it paused 2.48 s, else 0.12 s or less) | 3 of 3 |
| Own threads only (4 on 2 CPUs) | cannot tell, own threads waited for each other | 3 of 3 |
| Own threads and a small neighbour | others first, own threads second | **order misleading**, 3 of 3 |
| Disk reads in a loop | disk | 3 of 3 |

In the last mixed case others caused about 1 s of wait and its own threads about 5 s: read the amounts, not only the
first line. An early version got the main neighbour case wrong; two rules were added because of that, using these cases.

**Not tested:** any hosting platform, Docker itself (the `Dockerfile` was never built), the x86-64 program (it only
compiles), a machine that reports steal, gVisor, lxcfs, Firecracker. cgroup v1 was tried once, with a limit only.

## Build

`./scripts/verify.sh` runs all checks and builds static Linux programs in `target/<target>/release/`. It needs the
toolchain in `rust-toolchain.toml`. There are no dependencies. For a web service image (non-root), use the `Dockerfile`.

Licence: Apache-2.0
