#!/bin/sh
CG=/sys/fs/cgroup
echo +cpu +cpuset +io > $CG/cgroup.subtree_control
# A container: own cgroup, cgroup/mount/PID namespaces, own root, non-root probe.
box() { # name cpus limit
  mkdir -p $CG/$1; echo $2 > $CG/$1/cpuset.cpus; [ -n "$3" ] && echo "$3" > $CG/$1/cpu.max
  mkdir -p /tmp/$1/proc /tmp/$1/sys/fs/cgroup /tmp/$1/dev
  cp -r /bin /lib /tmp/$1/; touch /tmp/$1/dev/vda /tmp/$1/dev/null
}
enter() { # cgroup root command
  g=$1; r=$2; shift 2
  sh -c 'echo $$ > '$CG/$g'/cgroup.procs; exec ns cg /usr/bin/unshare -m -p -f sh -c "mount -t proc proc '$r'/proc; mount -t cgroup2 -o ro cg '$r'/sys/fs/cgroup; mount --bind /dev/null '$r'/dev/null; mount --bind /dev/vda '$r'/dev/vda; exec chroot '$r' \"\$@\"" x "$@"' x "$@"
}
spin() { i=0; s=""; while [ $i -lt $1 ]; do s="$s while :; do :; done &"; i=$((i+1)); done; echo "$s"; }
probe() { echo "exec ns drop /bin/slowdown-probe --window 10s $FMT"; }
stop() {
  for g in mid/box box near; do [ -d $CG/$g ] && echo 1 > $CG/$g/cgroup.kill; done; sleep 0.5
  for g in mid/box mid box near; do [ -d $CG/$g ] && rmdir $CG/$g; done; rm -rf /tmp/box /tmp/near
}
near() { box near $1; enter near /tmp/near sh -c "$(spin $2) wait" & }
say() { echo; echo "=== CASE $1 | round $ROUND"; }
case_idle()     { say "idle: no other load"; box box 0-1; enter box /tmp/box sh -c "$(probe)"; stop; }
case_neigh()    { say "neighbour: box runs 2 busy loops, neighbour runs 4 on the same 2 CPUs"; box box 0-1; near 0-1 4; enter box /tmp/box sh -c "$(spin 2) $(probe)"; stop; }
case_quietn()   { say "neighbour, quiet box: box runs only the probe, neighbour runs 4 loops on the same 2 CPUs"; box box 0-1; near 0-1 4; enter box /tmp/box sh -c "$(probe)"; stop; }
case_away()     { say "neighbour on other CPUs: box runs 1 loop on CPUs 0-1, neighbour 2 loops on CPUs 2-3"; box box 0-1; near 2-3 2; enter box /tmp/box sh -c "$(spin 1) $(probe)"; stop; }
case_limit()    { say "own limit 0.5 cores: box runs 1 loop, no neighbour"; box box 0-1 "50000 100000"; enter box /tmp/box sh -c "$(spin 1) $(probe)"; stop; }
case_both()     { say "both: own limit 0.5 cores, box runs 2 loops, neighbour 4 on the same 2 CPUs"; box box 0-1 "50000 100000"; near 0-1 4; enter box /tmp/box sh -c "$(spin 2) $(probe)"; stop; }
case_above()    { say "limit 0.5 cores on the parent group only: box runs 1 loop, no neighbour"; mkdir $CG/mid; echo +cpu +cpuset +io > $CG/mid/cgroup.subtree_control; echo "50000 100000" > $CG/mid/cpu.max; box box 0-1; rmdir $CG/box; mkdir $CG/mid/box; echo 0-1 > $CG/mid/box/cpuset.cpus; enter mid/box /tmp/box sh -c "$(spin 1) $(probe)"; stop; }
case_threads()  { say "own threads: box runs 4 loops on 2 CPUs, no limit, no neighbour"; box box 0-1; enter box /tmp/box sh -c "$(spin 4) $(probe)"; stop; }
case_disk()     { say "disk: box reads /dev/vda with direct I/O in a loop"; box box 0-1; enter box /tmp/box sh -c "while :; do dd if=/dev/vda of=/dev/null bs=4k iflag=direct 2>/dev/null; done & $(probe)"; stop; }
case_small()    { say "own threads, small neighbour: box runs 4 loops, neighbour 1 loop capped at 0.2 cores, same 2 CPUs"; box box 0-1; near 0-1 1; echo "20000 100000" > $CG/near/cpu.max; enter box /tmp/box sh -c "$(spin 4) $(probe)"; stop; }
case_burst()    { say "neighbour, bursty box: box does short jobs with sleeps, neighbour 4 loops on the same 2 CPUs"; box box 0-1; near 0-1 4; enter box /tmp/box sh -c "while :; do i=0; while [ \$i -lt 20000 ]; do i=\$((i+1)); done; sleep 0.05; done & $(probe)"; stop; }
case_spare()    { say "limit not reached: own limit 1.5 cores, box runs 1 loop, neighbour 4 loops on the same 2 CPUs"; box box 0-1 "150000 100000"; near 0-1 4; enter box /tmp/box sh -c "$(spin 1) $(probe)"; stop; }
case_abovenb()  { say "limit 0.5 cores on the parent group and a neighbour: box runs 1 loop, neighbour 4 on the same 2 CPUs"; mkdir $CG/mid; echo +cpu +cpuset +io > $CG/mid/cgroup.subtree_control; echo "50000 100000" > $CG/mid/cpu.max; box box 0-1; rmdir $CG/box; mkdir $CG/mid/box; echo 0-1 > $CG/mid/box/cpuset.cpus; near 0-1 4; enter mid/box /tmp/box sh -c "$(spin 1) $(probe)"; stop; }
for ROUND in $ROUNDS; do
  FMT=--json; [ $ROUND = 1 ] && FMT=
  for c in ${CASES:-idle neigh quietn away limit both above threads disk small burst spare abovenb}; do case_$c; done
done
