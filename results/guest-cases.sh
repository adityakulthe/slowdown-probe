#!/bin/sh
# Runs slowdown-probe in small hand-made containers with a known cause of delay.
#
# Needs: root on a Linux machine you can load for 15 minutes, 4 or more CPUs, cgroup v2 with
# pressure files (kernel option psi=1 on some systems), and unshare and setpriv from util-linux.
#
#   PROBE=/path/to/slowdown-probe COMMIT=$(git rev-parse HEAD) DISK=/dev/vda sh guest-cases.sh
#
# ROUNDS="1 2 3"   how often; round 1 prints text, the others JSON
# CASES="idle"     only these cases
# Q=50000          CPU limit in microseconds per 100 ms, where a case says "limit Q"
# N=4              busy loops of the neighbour
# On a machine with systemd, run it in a unit with Delegate=yes (systemd-run -p Delegate=yes ...). Otherwise systemd can
# switch the CPU limits off in the middle of the run. The script stops when it sees that.
# The cases steal, stealone, stealquiet, stealnb and steallimit are not in the default list. They need a machine whose
# provider really holds its CPUs back, for example an AWS T3 in "standard" credit mode without credits.
#
# DISK is only read. Every case prints what a right answer is. That line was written before the run.
set -u
PROBE=${PROBE:-/bin/slowdown-probe} DISK=${DISK:-/dev/vda} Q=${Q:-50000} N=${N:-4}
CG=/sys/fs/cgroup
case ${1:-} in # the two steps of enter(), below
  --join) echo $$ > $2/cgroup.procs; shift 2; exec "$@" ;;
  --inside)
    umount -l /proc; mount -t proc proc /proc; umount -l $CG; mount -t cgroup2 cg $CG
    eval "$2"; exit ;;
esac
for c in cpu cpuset io memory; do echo +$c > $CG/cgroup.subtree_control; done
ip link set lo up 2>/dev/null

make() { mkdir -p $CG/$1; echo "$2" > $CG/$1/cpuset.cpus; [ -z "${3:-}" ] || echo "$3" > $CG/$1/cpu.max; }
# A container: own cgroup, own cgroup, mount and process namespaces, probe without root rights.
# With OWN_VIEW= it sees the cgroups of the whole machine, like Docker with --cgroupns=host.
enter() { # cgroup shell-commands [inner group to run in]
  sh "$0" --join $CG/$1 ${OWN_VIEW-unshare -C} sh "$0" --join $CG/$1/${3:-} unshare -m -p -f sh "$0" --inside "$2"
}
spin() { i=0; s=""; while [ $i -lt $1 ]; do s="$s while :; do :; done &"; i=$((i+1)); done; echo "$s"; }
job() { echo "i=0; while [ \$i -lt $1 ]; do i=\$((i+1)); done"; }
DROP="setpriv --reuid 65532 --regid 65532 --clear-groups"
probe() { echo "exec $DROP $PROBE --window 10s $FMT"; }
near() { make near $1; enter near "$(spin $2) wait" & }
stop() {
  for g in mid box near; do [ ! -d $CG/$g ] || echo 1 > $CG/$g/cgroup.kill; done; sleep 0.5
  for g in mid/box mid box/app box/probe box near; do [ ! -d $CG/$g ] || rmdir $CG/$g; done
}
under() { # limit on the parent group only
  mkdir $CG/mid; echo "+cpu +cpuset" > $CG/mid/cgroup.subtree_control; echo "$1 100000" > $CG/mid/cpu.max; make mid/box 0-1
}
# Two groups inside the container: the application, with an optional limit, and the probe.
inner() { # cpu.max of the application's group
  mkdir $CG/box/app $CG/box/probe
  echo "sh -c 'echo \$\$ > /sys/fs/cgroup/app/cgroup.procs; while :; do :; done' &
    echo +cpu > /sys/fs/cgroup/cgroup.subtree_control; echo '$1' > /sys/fs/cgroup/app/cpu.max; $(probe)"
}
say() { echo; echo "=== CASE $1 | round $ROUND"; echo "=== RIGHT: $2"; }

case_idle() { say "idle: no other load" "no slowdown seen"
  make box 0-1; enter box "$(probe)"; }
case_neigh() { say "neighbour: box runs 2 loops, neighbour $N, same 2 CPUs" "others on the host"
  make box 0-1; near 0-1 $N; enter box "$(spin 2) $(probe)"; }
case_quietn() { say "neighbour, quiet box: only the probe, neighbour $N loops, same 2 CPUs" "cannot tell, only the probe ran; or no slowdown seen"
  make box 0-1; near 0-1 $N; enter box "$(probe)"; }
case_away() { say "neighbour on other CPUs: box 1 loop on CPUs 0-1, neighbour 2 loops on CPUs 2-3" "no slowdown seen"
  make box 0-1; near 2-3 2; enter box "$(spin 1) $(probe)"; }
case_limit() { say "own limit $Q: box runs 1 loop, no neighbour" "own limit"
  make box 0-1 "$Q 100000"; enter box "$(spin 1) $(probe)"; }
case_both() { say "own limit $Q and neighbour: box runs 2 loops, neighbour $N, same 2 CPUs" "own limit; others at least as a doubt"
  make box 0-1 "$Q 100000"; near 0-1 $N; enter box "$(spin 2) $(probe)"; }
case_above() { say "limit $Q on the parent group: box runs 1 loop, no neighbour" "limit above"
  under $Q; enter mid/box "$(spin 1) $(probe)"; }
case_threads() { say "own threads: box runs 4 loops on 2 CPUs, no limit, no neighbour" "cannot tell, own threads"
  make box 0-1; enter box "$(spin 4) $(probe)"; }
case_disk() { say "disk: box reads the disk with direct I/O in a loop" "disk"
  make box 0-1; enter box "while :; do dd if=$DISK of=/dev/null bs=4k iflag=direct 2>/dev/null; done & $(probe)"; }
case_small() { say "own threads, small neighbour: box runs 4 loops, neighbour 1 loop with limit 0.2 cores, same 2 CPUs" "own threads as the largest part, others at most as a smaller one"
  make box 0-1; near 0-1 1; echo "20000 100000" > $CG/near/cpu.max; enter box "$(spin 4) $(probe)"; }
case_burst() { say "neighbour, bursty box: short jobs with sleeps, neighbour $N loops, same 2 CPUs" "others on the host"
  make box 0-1; near 0-1 $N; enter box "while :; do $(job 20000); sleep 0.05; done & $(probe)"; }
case_spare() { say "limit not reached: own limit 1.5 cores, box runs 1 loop, neighbour $N, same 2 CPUs" "others on the host"
  make box 0-1 "150000 100000"; near 0-1 $N; enter box "$(spin 1) $(probe)"; }
case_abovenb() { say "limit $Q on the parent group and neighbour: box runs 1 loop, neighbour $N, same 2 CPUs" "limit above; others at least as a doubt"
  under $Q; near 0-1 $N; enter mid/box "$(spin 1) $(probe)"; }
case_abovelow() { say "limit 0.2 cores on the parent group and neighbour: box runs 1 loop, neighbour $N, same 2 CPUs" "limit above, not others alone"
  under 20000; near 0-1 $N; enter mid/box "$(spin 1) $(probe)"; }
case_wide() { say "short wide bursts: own limit 1 core, box runs 4 short jobs at once on 4 CPUs, then sleeps, no neighbour" "own limit"
  make box 0-3 "100000 100000"; enter box "while :; do for t in 1 2 3 4; do ($(job 40000)) & done; wait \$!; sleep 0.4; done & $(probe)"; }
case_widenb() { say "short wide bursts and neighbour: the same with $((N*2)) neighbour loops on the 4 CPUs" "own limit and others, one of them may be a doubt"
  make box 0-3 "100000 100000"; near 0-3 $((N*2)); enter box "while :; do for t in 1 2 3 4; do ($(job 40000)) & done; wait \$!; sleep 0.4; done & $(probe)"; }
case_tiny() { say "very small limit: own limit 0.02 cores, only the probe, no neighbour" "cannot tell, only the probe ran; or no slowdown seen"
  make box 0-1 "2000 100000"; enter box "$(probe)"; }
case_nested() { say "groups inside: the application's inner group has limit $Q and runs 1 loop, the probe is in another inner group" "limit inside the container"
  make box 0-1; I=$(inner "$Q 100000"); enter box "$I" probe; }
case_nestednb() { say "groups inside and neighbour: application 1 loop without a limit, probe in another inner group, neighbour $N, same 2 CPUs" "others on the host"
  make box 0-1; near 0-1 $N; I=$(inner "max 100000"); enter box "$I" probe; }
case_frozen() { say "frozen: box runs 1 loop and is frozen for 3 s of the window, no neighbour" "cannot tell, the probe did not run for about 3 s"
  make box 0-1; (sleep 4; echo 1 > $CG/box/cgroup.freeze; sleep 3; echo 0 > $CG/box/cgroup.freeze) &
  enter box "$(spin 1) $(probe)"; }
case_crowd() { say "many own threads and a part-time neighbour: box runs 8 loops, neighbour 1 loop with limit 0.5 cores (25% of the 2 CPUs)" "own threads as the largest part, others at most as a smaller one"
  make box 0-1; near 0-1 1; echo "50000 100000" > $CG/near/cpu.max; enter box "$(spin 8) $(probe)"; }
case_serve() { say "web mode under a neighbour: box runs 2 loops, neighbour $N, same 2 CPUs" "others on the host, on / and on /metrics"
  make box 0-1; near 0-1 $N
  enter box "$(spin 2) $DROP $PROBE --serve --port 8099 --window 10s & sleep 13; wget -qO- http://127.0.0.1:8099/ | head -8; wget -qO- http://127.0.0.1:8099/metrics | grep ' 1\$'"; }
case_memory() { say "memory: box runs a program that needs 100 MB with memory.high at 30 MB, no neighbour" "memory"
  make box 0-1; echo 30M > $CG/box/memory.high; enter box "while :; do head -c 100000000 /dev/zero | tail -n 1 >/dev/null; done & $(probe)"; }
case_onecpu() { say "one CPU, groups inside: one inner group has limit 0.1 cores and runs 1 loop, another runs 1 loop without a limit, neighbour 1 loop" "others on the host, at least as a doubt; the limit inside may be named too"
  make box 0; near 0 1; I=$(inner "10000 100000"); enter box "$(spin 1) $I" probe; }
case_weight() { say "low CPU weight: box has weight 10 of 100 and runs 1 loop, neighbour $N, same 2 CPUs" "others on the host"
  make box 0-1; echo 10 > $CG/box/cpu.weight; near 0-1 $N; enter box "$(spin 1) $(probe)"; }
case_hostview() { say "whole machine visible: box runs 2 loops and sees the cgroups of the machine, neighbour $N, same 2 CPUs" "cannot tell, others not blamed, only a part could be measured"
  make box 0-1; near 0-1 $N; OWN_VIEW=; enter box "$(spin 2) $(probe)"; unset OWN_VIEW; }
case_onepause() { say "one short pause: own limit 2 cores on 4 CPUs, box runs 1 loop and once 4 short jobs at the same time, no neighbour" "no slowdown seen"
  make box 0-3 "200000 100000"; enter box "$(spin 1) (sleep 5; for t in 1 2 3 4; do ($(job 40000)) & done; wait) & $(probe)"; }

case_steal() { say "real steal: the provider holds back the machine's CPUs, box runs 4 loops on 4 CPUs, no neighbour" "steal, or cannot tell with steal named; no neighbour and no limit blamed"
  make box 0-3; enter box "$(spin 4) $(probe)"; }
case_stealone() { say "real steal, box runs 1 loop on CPUs 0-1 while 2 loops outside on CPUs 2-3 use up the machine's share" "steal, or cannot tell with steal named; not others alone"
  make box 0-1; near 2-3 2; enter box "$(spin 1) $(probe)"; }
case_stealquiet() { say "real steal, quiet box: only the probe, 4 loops outside on all 4 CPUs" "cannot tell, only the probe ran; or others and steal; no limit blamed"
  make box 0-3; near 0-3 4; enter box "$(probe)"; }
case_stealnb() { say "real steal and neighbour: box runs 2 loops, neighbour $N, same 2 CPUs" "others and steal, one of them may be a doubt"
  make box 0-1; near 0-1 $N; enter box "$(spin 2) $(probe)"; }
case_steallimit() { say "real steal and own limit $Q: box runs 2 loops on CPUs 0-1, 2 loops outside on CPUs 2-3" "own limit; steal at least as a doubt if it is large"
  make box 0-1 "$Q 100000"; near 2-3 2; enter box "$(spin 2) $(probe)"; }

case_halfnb() { say "own limit 0.2 cores and a half-busy neighbour: box runs 1 loop tied to CPU 0 of 0-3, neighbour 1 loop with limit 0.45 cores on CPU 0" "own limit; others at least as a doubt"
  make box 0-3 "20000 100000"; make near 0; echo "45000 100000" > $CG/near/cpu.max; enter near "$(spin 1) wait" &
  enter box "taskset -c 0 sh -c 'while :; do :; done' & $(probe)"; }
case_halfin() { say "limit inside and a half-busy neighbour elsewhere: inner group with limit 0.2 cores on CPU 0; short jobs tied to CPU 1, where a neighbour runs 1 loop with limit 0.4 cores" "limit inside; others at least as a doubt"
  make box 0-3; make near 1; echo "40000 100000" > $CG/near/cpu.max; enter near "$(spin 1) wait" &
  I=$(inner "20000 100000"); enter box "taskset -c 1 sh -c 'while :; do i=0; while [ \$i -lt 20000 ]; do i=\$((i+1)); done; sleep 0.05; done' & $I" probe; }

# systemd may switch controllers off again; then limits and CPU sets are silently ignored.
controls() { for c_ in cpu cpuset io memory; do grep -qw $c_ $CG/cgroup.subtree_control || { echo "STOP: the $c_ controller was switched off; run this in a unit with Delegate=yes"; stop; exit 1; }; done; }

echo "kernel: $(uname -srm)"
echo "CPUs: $(nproc)"
echo "commit: ${COMMIT:-not given}"
echo "program: $(sha256sum $PROBE | cut -d' ' -f1)"
echo "parameters: Q=$Q N=$N"
ALL="idle neigh quietn away limit both above threads disk small burst spare abovenb abovelow wide widenb tiny nested nestednb frozen crowd serve memory onecpu weight hostview onepause halfnb halfin"
for ROUND in ${ROUNDS:-1 2 3}; do
  FMT=--json; [ $ROUND != 1 ] || FMT=
  for c in ${CASES:-$ALL}; do echo "--- stat before"; grep ^cpu /proc/stat; controls; case_$c; controls; echo "--- stat after"; grep ^cpu /proc/stat; stop; done
done 2>&1
