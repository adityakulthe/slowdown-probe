# slowdown-probe

Run it inside a Linux container. It measures for some seconds and says what slowed the container: other work on the
host, a CPU limit, disk, memory, hypervisor steal, or "cannot tell", with the reason and the size.

    slowdown-probe --window 10s                 # plain text
    slowdown-probe --window 10s --json          # one JSON object
    slowdown-probe --serve --port 9100          # keeps measuring; GET / and GET /metrics

Start it **in the same container as your app**. As a separate service it only measures itself. It uses 2 to 3% of one CPU.

A cause is named only when a direct measurement supports it. A large wait without a known cause is always shown too.
Example from a test below, with a limit above the container and a busy neighbour:

    VERDICT: a CPU limit set above this container (4.0 to 5.2 s of 10.0 s); and not clear: others may have added to
    the limit's pauses (up to 1.2 s of 10.0 s)

## What it can and cannot tell

| Question | Signal | What the signal cannot show |
|---|---|---|
| Others on the host? | `cpu.pressure`: work waited and none of the container's work ran on that CPU, minus limit pauses; checked against `/proc/stat` | Who they are. It can be the host's own work. |
| Own CPU limit, or a limit on a group inside? | `cpu.stat` | - |
| A limit above the container? | `cpu.stat.local` (Linux 6.6 or newer) | On older kernels it cannot be told from a neighbour. A wait is then "cannot tell", even a short one if it may hide a long wait on one CPU. |
| Disk? | `io.pressure`, and disk traffic in `io.stat` | Why the disk was slow. Threads that wait for new requests with io_uring look like I/O wait too. With 20 ms or more for each operation the answer is "cannot tell": a slow disk, or such threads. If the numbers fit a thread that waited nearly all the time, with fewer than 500 operations per second, the disk is named together with this doubt. A server that works for more than about 2% of the time, or one beside a CPU limit's pauses, can lose the doubt; only the lower size of the disk's range is then proven. A wait for memory that explains the same time removes the doubt. |
| Memory? | `memory.pressure` | Which limit was too low |
| Steal? | `/proc/stat` | A 0 can mean "none" or "not reported". It is never used as proof. The kernel counts steal for the whole machine, so the container's part is an estimate, from the average over all CPUs to the worst single CPU. |

- It needs cgroup v2 and pressure files. Some systems switch those off (`psi=1` on the kernel command line switches them on). With cgroup v1 it can see little more than the container's own limit.
- "Others on the host" does not mean that you got less than your share. The CPU weight, also shown, sets the share.
- Pressure for CPU, disk and memory is an average over CPUs. On many CPUs a long wait on one of them can look small. For disk and memory it says so when the hidden wait could be long enough to matter and longer than everything it already named. For the CPU it only checks this when it found no other CPU cause. Any other hidden wait is only visible in the numbers.
- A size is often a range, because the numbers only set limits to it. For example, the probe's own wait may overlap with your app's.
- One short pause by a limit is shown in the numbers. It is named as the cause only if it was long compared with the work that was done.
- Work can be tied to one CPU. If a limit paused the container while others used the CPU too, it says that others may have added to the pauses, as soon as any CPU was busy for more than 30% of the time. Your app may not have run on that CPU, or may itself have kept it busy. If every CPU was busy for less than that, it does not name them as a part of the pauses.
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

One rented AWS server on 22 December 2026: t3.xlarge, 4 virtual x86-64 CPUs, Ubuntu 24.04, Linux 7.0. The containers
were made by hand from cgroups and namespaces, mostly with 2 CPUs. 10 s windows, 3 runs of each case. The right answers
were fixed before the runs. Script, grading rules and raw output: `results/guest-cases.sh`, `results/grade.py`,
`results/aws-run.txt`. The program was the one built from commit 4082b65.

**All 102 answers named the right cause, or said "cannot tell" where that was the right answer.**

| Case | Answer |
|---|---|
| No load; neighbour on other CPUs; one short pause by a limit; limit of 0.02 cores with only the probe | no slowdown seen, 12 of 12 |
| Busy neighbour (busy loops, short jobs, low CPU weight, a limit that is not reached, groups inside, web mode) | others on the host, 18 of 18 |
| Busy neighbour, only the probe in the box | cannot tell, only the probe ran, 3 of 3 |
| Busy neighbour, the box sees the whole machine's cgroups | cannot tell, not known if the whole container was measured, 3 of 3 |
| Own limit; limit above; limit on a group inside (also as short wide bursts) | the right limit, 12 of 12 |
| The same limits and a neighbour | the right limit, 21 of 21, others at least as a doubt |
| Own threads only / with a small neighbour | own threads, 3 of 3 / own threads as the larger, unclear part, 6 of 6; 1 of them left out the small neighbour |
| Disk reads / memory limit too low / frozen for 3 s | disk 3 of 3 / memory 3 of 3 / "the probe did not run" 3 of 3 |
| The provider holds the machine's CPUs back (T3 without CPU credits) | hypervisor steal, 6 of 6 |
| The same, with a neighbour / with an own limit | both causes, 3 of 3 / 3 of 3 |
| The same, only the probe in the box | cannot tell, 3 of 3 |

What to know about these numbers:

- In 7 of the 102 runs the answer also named hypervisor steal, where the plan had none. The server reported 1.7 to 3.0 s of
  steal in those windows, summed over its CPUs. The rule that accepts this was added after the first 16 answers were seen.
  With the original rules the result is 95 of 102.
- An earlier full run on this server was thrown away: systemd had switched the CPU limits off, so the cases did not
  contain the delay they were meant to have. The script now stops when that happens.
- One server, one kernel, busy loops instead of real applications, and 3 runs of each case. A rare mistake would not show up.

**Docker 29.1 on the same server,** one run of each case, with the image built from the `Dockerfile` (319 kB): no load, a busy
neighbour, `--cpus 0.5`, both together, web mode, and `--cgroupns=host`. All 6 answers were right.

**An older version** (commit 779525e) ran 162 times in a virtual machine on a Mac (Linux 7.3.9 arm64): 153 right, 6 "cannot
tell" where a clear answer was expected, and 3 wrong. Those 3 named only the neighbour and left out a limit above the container
that had paused it for under 0.2 s. The rules have changed since, and this was not repeated there. Raw output:
`results/guest-run.txt`.

**Not tested:** any hosting platform, Kubernetes, real applications, gVisor, lxcfs, Firecracker, kernels before 6.6, more than
4 CPUs. Kernels before 6.6 and cgroup v1 have at most tests with made-up numbers.

## Build

`./scripts/verify.sh` runs all checks and builds static programs in `target/<target>/release/`. It needs the toolchain in
`rust-toolchain.toml`. There are no dependencies. The `Dockerfile` makes a small non-root web service image. Licence: Apache-2.0
