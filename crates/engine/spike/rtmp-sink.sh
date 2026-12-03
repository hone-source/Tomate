#!/bin/bash
# Destino RTMP de prueba en 127.0.0.1:<puerto>: ffmpeg escucha, guarda lo que recibe en
# <prefijo>-<ns>.flv (uno por conexión, sin recodificar) y vuelve a escuchar cuando se corta.
# Es una herramienta de prueba (la regla 4 de CLAUDE.md afecta a la app, no a esto).
# Uso: crates/engine/spike/rtmp-sink.sh <puerto> <prefijo>
set -u
port=$1
prefix=$2
while true; do
    ffmpeg -nostdin -hide_banner -loglevel warning -listen 1 -f flv \
        -i "rtmp://127.0.0.1:$port/live/key" -c copy -f flv "$prefix-$(date +%s%N).flv" 2>>"$prefix.log"
    sleep 0.2
done
