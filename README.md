# slowdown-probe

Run it inside a Linux container. It measures for some seconds and says what slowed the container: other work on the
host, a CPU limit, disk, memory, hypervisor steal, or "cannot tell", with the reason and the size.

    slowdown-probe --window 10s                 # plain text
    slowdown-probe --window 10s --json          # one JSON object
    slowdown-probe --serve --port 9100          # keeps measuring; GET / and GET /metrics

Start it **in the same container as your app**. As a separate service it only measures itself. It uses 2 to 3% of one CPU.

A cause is named only when a direct measurement supports it. A large wait without a known cause is always shown too.
Example from a test below, with a limit above the container and a busy neighbour:

    VERDICT: a CPU limit set above this container (3.6 to 7.2 s of 10.0 s); and not clear: others may have added to
    the limit's pauses (up to 3.6 s of 10.0 s)

## What it can and cannot tell

| Question | Signal | What the signal cannot show |
|---|---|---|
| Others on the host? | `cpu.pressure`: work waited and none of the container's work ran on that CPU, minus limit pauses; checked against `/proc/stat` | Who they are. It can be the host's own work. |
| Own CPU limit, or a limit on a group inside? | `cpu.stat` | - |
| A limit above the container? | `cpu.stat.local` (Linux 6.6 or newer) | On older kernels it cannot be told from a neighbour. A wait is then "cannot tell", even a short one if it may hide a long wait on one CPU. |
| Disk? | `io.pressure`, and disk traffic in `io.stat` | Why the disk was slow. Threads that wait for new requests with io_uring look like I/O wait too. With 20 ms or more for each operation the answer is "cannot tell": a slow disk, or such threads. If the numbers fit a thread that waited nearly all the time, with fewer than 500 operations per second, the disk is named together with this doubt. A wait for memory that explains the same time removes the doubt. |
| Memory? | `memory.pressure` | Which limit was too low |
| Steal? | `/proc/stat` | A 0 can mean "none" or "not reported". It is never used as proof. The kernel counts steal for the whole machine, so the container's part is an estimate, from the average over all CPUs to the worst single CPU. |

- It needs cgroup v2 and pressure files. Some systems switch those off (`psi=1` on the kernel command line switches them on). With cgroup v1 it can see little more than the container's own limit.
- "Others on the host" does not mean that you got less than your share. The CPU weight, also shown, sets the share.
- Pressure for CPU, disk and memory is an average over CPUs. On many CPUs a long wait on one of them can look small. It says so when the hidden wait could be long enough to matter and longer than everything it already named; any other is only visible in the numbers.
- A size is often a range, because the numbers only set limits to it. For example, the probe's own wait may overlap with your app's.
- One short pause by a limit is shown in the numbers. It is named as the cause only if it was long compared with the work that was done.
- Work can be tied to one CPU. If a limit paused the container while others used the CPU too, it says that others may have added to the pauses, as soon as any CPU was busy for more than 30% of the time. Your app may not have run on that CPU, or may itself have kept it busy. If every CPU was busy for less than that, it does not mention them.
- When the container's own threads wait for each other, it says so and does not count that as a neighbour.
- If it sees the machine's whole cgroup tree (a privileged Kubernetes pod, or Docker with `--cgroupns=host`), it cannot know whether its own cgroup is the whole container. It then names that cgroup and does not blame others.
- If the probe itself was stopped for a while (a frozen container), it says so. A pause of the whole machine may stay invisible.
- Missing, reset or impossible numbers are "not available", never 0. If the verdict needs one of them, "nothing found" becomes "cannot tell".
- Network, databases, locks and slow code are not measured.
- The thresholds (for example 5% of the window) are our judgement, not a standard. See `src/classify.rs`.

Kernel documentation: [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html),
[pressure](https://docs.kernel.org/accounting/psi.html), [CPU limits](https://docs.kernel.org/scheduler/sched-bwc.html),
[schedstat](https://docs.kernel.org/scheduler/sched-stats.html), [/proc/stat](https://docs.kernel.org/filesystems/proc.html).

## Web mode

It has no password. It listens on 127.0.0.1:8080, or on every address when the platform sets `PORT`.
`--port` and `--listen` override that; use `--port` when your app already uses `PORT`. The Docker image listens on every
address, also without `PORT`. With Docker, add `--init`.

## Measured results

One virtual machine on a Mac: Linux 7.3.9 arm64, 4 virtual CPUs, `psi=1`. The containers were made by hand from cgroups
and namespaces, mostly with 2 CPUs. 27 cases, 6 runs each, 10 s windows, three sets of parameters. The rules and the right
answers were fixed before the runs. The Mac also did other work at the time. Script and raw output, with the program version:
`results/`.

These runs measured the program at commit 779525e; its rules have changed since, and the runs were not repeated.

No run named a cause that was not there. But 3 of the 162 runs were wrong without showing a doubt: they named only the
neighbour and left out the limit above the container. 6 more runs said "cannot tell" where a clear answer was expected.
All 9 are in bold.

| Case | Answer in 6 runs |
|---|---|
| No load; neighbour on other CPUs | no slowdown seen 10 of 12; **2 false alarms**: "cannot tell", the timed loop ran slower |
| Own limit, reached once for a moment | no slowdown seen 6 of 6 |
| Busy neighbour (box with 2 busy loops / short jobs) | others on the host 10 of 12, in 1 after a larger "not clear: its own threads"; **2 "cannot tell"**: its own threads or others |
| Busy neighbour, web mode | others 5 of 6, in 2 after a larger "not clear: its own threads"; **1 "cannot tell"**: its own threads or others |
| Busy neighbour, box with a low CPU weight | others 6 of 6 |
| Busy neighbour, only the probe in the box | cannot tell, only the probe ran, 6 of 6 |
| Busy neighbour, the box sees the whole machine's cgroups | cannot tell, not known if the whole container was measured, 6 of 6 |
| Limit not reached, or groups inside; and a neighbour | others 11 of 12; **1 "cannot tell"**: the average may hide a longer wait |
| Own limit; short wide bursts on 4 CPUs; limit on a group inside | the right limit, 18 of 18 |
| Own limit and neighbour (loops / wide bursts) | own limit 12 of 12; others as a cause 3, only as a doubt 9; in 3 a larger "not clear: its own threads" came first |
| One CPU: limit on one group inside, another group without a limit, and a neighbour | limit inside 6 of 6; others only as a doubt, 6 of 6 |
| Limit above the container | limit above 6 of 6 |
| Limit above and neighbour (0.5 or 0.3 cores / 0.2 cores) | limit above 9 of 12; **3 named only others**: the limit had paused it for under 0.2 s |
| Own threads only | cannot tell, own threads, 6 of 6 |
| Many own threads and a small neighbour (two cases) | own threads as the larger, unclear part and others as the smaller cause, 12 of 12 |
| Disk reads | disk 6 of 6, each with a small doubt about a CPU wait of under 0.5 s |
| Memory limit too low / frozen for 3 s | memory 6 of 6 / "the probe did not run" for 3.1 s, 6 of 6 |
| Limit of 0.02 cores, only the probe | no cause, 6 of 6 |

**Not tested:** any hosting platform, Docker (the `Dockerfile` was never built), the x86-64 program (it only compiles),
real steal, gVisor, lxcfs, Firecracker, kernels before 6.6, more than 4 CPUs. These and cgroup v1 have at most tests with
made-up numbers.

## Build

`./scripts/verify.sh` runs all checks and builds static programs in `target/<target>/release/`. It needs the toolchain in
`rust-toolchain.toml`. There are no dependencies. The `Dockerfile` makes a small non-root web service image. Licence: Apache-2.0
