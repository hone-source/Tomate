#!/bin/bash
# Fase C del spike 2: lanza los destinos de prueba, el motor (escenario `dest`) y, a tiempos fijos,
# inyecta fallos en los destinos desde el host (el sandbox de tools/sdk no ve sus procesos).
#
# Uso: crates/engine/spike/fase-c.sh <nombre> [--fault T:KIND:DUR:DESTINO]... -- <args del motor>
#   KIND = down (mata el destino DUR s y lo vuelve a lanzar) | stop (SIGSTOP a ffmpeg DUR s)
#   T = segundo del motor en que se inyecta. DESTINO = A, B o C.
# Ejemplo: fase-c.sh reconexion --fault 60:down:20:B --fault 130:stop:30:B -- --seconds 200 --second-profile
set -u
root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
cleanup() {
    # Los patrones llevan un corchete para que pgrep no coincida con esta misma línea.
    pgrep -f '[r]tmp-sink\.sh' | xargs -r kill 2>/dev/null
    pgrep -f '[r]tmp://127\.0\.0\.1:1935[123]/live/key' | xargs -r kill -CONT 2>/dev/null
    pgrep -f '[r]tmp://127\.0\.0\.1:1935[123]/live/key' | xargs -r kill 2>/dev/null
}
cleanup # restos de una ejecución anterior
trap cleanup EXIT
name=$1
shift
faults=()
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    [ "$1" = "--fault" ] && faults+=("$2")
    shift 2
done
[ "${1:-}" = "--" ] && shift
out=spike-out/$name
rm -rf "$out"
mkdir -p "$out"
declare -A port=([A]=19351 [B]=19352 [C]=19353)
declare -A loop_pid

start_sink() { # $1 = A|B|C
    crates/engine/spike/rtmp-sink.sh "${port[$1]}" "$out/$1" &
    loop_pid[$1]=$!
}
ffmpeg_pids() { pgrep -f "[r]tmp://127.0.0.1:${port[$1]}/live/key"; }
for d in A B C; do start_sink "$d"; done
sleep 1

tools/sdk target/release/tomate-engine-spike dest --out "$out" "$@" >"$out/motor.log" 2>&1 &
engine=$!
epoch=
for _ in $(seq 1 100); do
    epoch=$(sed -n 's/^EPOCH_BASE_S=//p' "$out/motor.log" | head -1)
    [ -n "$epoch" ] && break
    sleep 0.2
done
[ -z "$epoch" ] && { echo "el motor no arrancó"; cat "$out/motor.log"; exit 1; }

inject() { # $1 = T:KIND:DUR:DEST
    IFS=: read -r t kind dur dest <<<"$1"
    local now wake
    now=$(date +%s.%N)
    wake=$(awk -v e="$epoch" -v t="$t" -v n="$now" 'BEGIN { w = e + t - n; print (w > 0 ? w : 0) }')
    sleep "$wake"
    echo "[$(awk -v e="$epoch" -v n="$(date +%s.%N)" 'BEGIN { printf "%.3f", n - e }')] inyección: $kind $dest durante $dur s" | tee -a "$out/inyecciones.log"
    case $kind in
        down)
            kill "${loop_pid[$dest]}" 2>/dev/null
            ffmpeg_pids "$dest" | xargs -r kill
            sleep "$dur"
            start_sink "$dest"
            ;;
        stop)
            ffmpeg_pids "$dest" | xargs -r kill -STOP
            sleep "$dur"
            ffmpeg_pids "$dest" | xargs -r kill -CONT
            ;;
    esac
    echo "[$(awk -v e="$epoch" -v n="$(date +%s.%N)" 'BEGIN { printf "%.3f", n - e }')] fin de la inyección: $kind $dest" | tee -a "$out/inyecciones.log"
}
for f in "${faults[@]}"; do inject "$f" & done
wait "$engine"
for d in A B C; do
    kill "${loop_pid[$d]}" 2>/dev/null
    ffmpeg_pids "$d" | xargs -r kill
done
wait 2>/dev/null
cat "$out/motor.log" | grep -vE "primer buffer enlazado|primer paquete|tránsito|alta de|baja de" | cut -c1-300
ls -la "$out"/*.flv 2>/dev/null
