#!/bin/sh
# Real Docker: image built from the repository's Dockerfile. Right answers written before the run.
exec 2>&1
cd /opt/lab/src && docker build -q -t probe:lab . || exit 1
docker image inspect probe:lab --format 'size {{.Size}} user {{.Config.User}}'; docker version --format 'docker {{.Server.Version}}'
say() { echo; echo "=== DOCKER $1"; echo "=== RIGHT: $2"; }
L='while :; do :; done'
app() { docker run -d --rm --name app "$@" busybox:stable sh -c "$L & $L & wait" >/dev/null; }
near() { docker run -d --rm --name near --cpuset-cpus 0-1 busybox:stable sh -c "$L & $L & $L & $L & wait" >/dev/null; }
end() { docker kill app near >/dev/null 2>&1; sleep 2; }
# the probe inside the application's own container, as a user would copy it in
inapp() { docker cp -q /opt/lab/probe-96c28a2 app:/slowdown-probe; docker exec -u 65532 app /slowdown-probe --window 10s | sed -n '1,8p'; }
say "idle image, command line" "no slowdown seen"; docker run --rm probe:lab --window 10s | head -6
say "neighbour container on the same 2 CPUs" "others on the host"; near; app --cpuset-cpus 0-1; sleep 1; inapp; end
say "docker run --cpus 0.5" "own limit"; app --cpuset-cpus 0-1 --cpus 0.5; sleep 1; inapp; end
say "both" "own limit; others at least as a doubt"; near; app --cpuset-cpus 0-1 --cpus 0.5; sleep 1; inapp; end
say "web mode with the image's default command" "answers on / and /metrics, health of the page; no cause named without load"
docker run -d --rm --init --name web -p 127.0.0.1:8090:8080 probe:lab >/dev/null; sleep 13
curl -s -m 5 -w '\nhttp %{http_code}\n' http://127.0.0.1:8090/ | head -5; curl -s -m 5 http://127.0.0.1:8090/metrics | grep -c '^[a-z]'; curl -s -m 5 -o /dev/null -w 'metrics http %{http_code}\n' http://127.0.0.1:8090/metrics
docker stats --no-stream --format 'web uses {{.MemUsage}}, cpu {{.CPUPerc}}' web; docker stop -t 3 web >/dev/null && echo stopped
say "whole machine's cgroups visible (--cgroupns=host)" "cannot tell; others not blamed"; near; docker run --rm --cgroupns=host --cpuset-cpus 0-1 probe:lab --window 10s | head -6; end
