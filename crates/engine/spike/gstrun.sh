#!/bin/bash
# Lanza un pipeline de gst-launch dentro del SDK durante N segundos y mide CPU, RSS y GPU.
# Uso: crates/engine/spike/gstrun.sh <segundos> <descripción del pipeline...>
# Salida: una línea con CPU media (% de un núcleo), RSS máximo (MiB) y GPU media (%),
# más la salida de gst-launch en $OUT (por defecto, gstrun.log en el directorio actual).
set -u

secs=$1
shift
root=$(cd "$(dirname "$0")/../../.." && pwd)
out=${OUT:-gstrun.log}
gpu=/sys/class/drm/card0/device/gpu_busy_percent

"$root/tools/sdk" gst-launch-1.0 -v -e "$@" >"$out" 2>&1 &
launcher=$!

# El proceso real es gst-launch-1.0, hijo del sandbox: esperar a que aparezca.
pid=
for _ in $(seq 1 100); do
    pid=$(pgrep -n -x gst-launch-1.0 || true)
    [ -n "$pid" ] && break
    sleep 0.1
done
if [ -z "$pid" ]; then
    echo "no arrancó gst-launch; ver $out"
    exit 1
fi

hz=$(getconf CLK_TCK)
ticks() { awk '{print $14+$15}' "/proc/$pid/stat" 2>/dev/null; }

sleep 2 # dejar que negocie y se estabilice antes de medir
t0=$(ticks)
w0=$(date +%s.%N)
gsum=0
gn=0
rss_max=0
for _ in $(seq 1 "$secs"); do
    sleep 1
    [ -d "/proc/$pid" ] || break
    g=$(cat "$gpu")
    gsum=$((gsum + g))
    gn=$((gn + 1))
    r=$(awk '/VmRSS/{print $2}' "/proc/$pid/status" 2>/dev/null || echo 0)
    [ "${r:-0}" -gt "$rss_max" ] && rss_max=$r
done
t1=$(ticks)
w1=$(date +%s.%N)
alive=no
[ -d "/proc/$pid" ] && alive=si

kill -INT "$pid" 2>/dev/null
sleep 2
kill "$pid" 2>/dev/null
wait "$launcher" 2>/dev/null

awk -v t0="${t0:-0}" -v t1="${t1:-0}" -v w0="$w0" -v w1="$w1" -v hz="$hz" \
    -v rss="$rss_max" -v gs="$gsum" -v gn="$gn" -v alive="$alive" 'BEGIN {
    cpu = (t1 - t0) / hz / (w1 - w0) * 100
    printf "cpu=%.0f%% rss_max=%.0fMiB gpu_media=%.0f%% vivo_al_final=%s\n", cpu, rss / 1024, (gn ? gs / gn : 0), alive
}'
