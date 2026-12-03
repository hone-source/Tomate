#!/bin/bash
# Mide la CPU del motor y de todos los procesos del browser-host (CEF) con la página de prueba a
# 30 fps, con DMA-BUF o con memfd. Uso: crates/engine/spike/cef-cpu.sh [--software]
# Lanza el escenario `cef`, espera 6 s a que se estabilice y mide durante 6 s.
set -u
root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
mkdir -p spike-out/cef-cpu
"$root/tools/sdk" target/release/tomate-engine-spike cef --seconds 10 "$@" --out spike-out/cef-cpu \
    > spike-out/cef-cpu/run.log 2>&1 &
sleep 6
sum_ticks() { # $1 = comm (truncado a 15 caracteres)
    local t=0 p
    for p in $(pgrep -x "$1"); do
        t=$((t + $(awk '{print $14+$15}' "/proc/$p/stat" 2>/dev/null || echo 0)))
    done
    echo "$t"
}
hz=$(getconf CLK_TCK)
b0=$(sum_ticks tomate-browser-); e0=$(sum_ticks tomate-engine-s)
sleep 6
b1=$(sum_ticks tomate-browser-); e1=$(sum_ticks tomate-engine-s)
n=$(pgrep -x tomate-browser- | wc -l)
awk -v b0="$b0" -v b1="$b1" -v e0="$e0" -v e1="$e1" -v hz="$hz" -v n="$n" 'BEGIN {
  printf "motor: %.1f %% de un núcleo; browser-host (CEF, %d procesos): %.1f %%\n", (e1-e0)/hz/6*100, n, (b1-b0)/hz/6*100 }'
wait
