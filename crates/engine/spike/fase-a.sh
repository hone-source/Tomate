#!/bin/bash
# Fase A del spike 2: compara compositor (CPU), vacompositor y glvideomixer delante de vah264enc
# con gst-launch (sin código Rust). Cada caso dura 15-20 s y es una sola ejecución.
# Uso: crates/engine/spike/fase-a.sh [directorio-de-salida]   (por defecto ./spike-out)
set -u
cd "$(dirname "$0")/../../.."
S=$(mkdir -p "${1:-spike-out}" && cd "${1:-spike-out}" && pwd)
run() { local name=$1; shift
  OUT=$S/a_$name.log crates/engine/spike/gstrun.sh "${DUR:-15}" "$@" > $S/a_$name.out 2>&1
  printf "%-10s %s | %s\n" "$name" "$(cat $S/a_$name.out)" "$(grep -o 'rendered: [0-9]*, dropped: [0-9]*, current: [0-9.]*, average: [0-9.]*' $S/a_$name.log | tail -1)"; }
srcs() { local fps=$1 m=$2
  echo "videotestsrc is-live=true pattern=smpte ! video/x-raw,format=BGRx,width=1920,height=1080,framerate=$fps/1 ! queue ! $m.sink_0 videotestsrc is-live=true pattern=ball ! video/x-raw,format=BGRA,width=800,height=450,framerate=$fps/1 ! queue ! $m.sink_1 videotestsrc is-live=true pattern=snow ! video/x-raw,format=NV12,width=1280,height=720,framerate=$fps/1 ! queue ! $m.sink_2"; }
SINK="h264parse ! fpsdisplaysink text-overlay=false sync=false video-sink=fakesink"
ENC="vah264enc bitrate=6000 rate-control=cbr"
for fps in 30 60; do
 run cpu_$fps compositor name=m sink_1::xpos=1100 sink_1::ypos=600 sink_2::width=480 sink_2::height=270 ! video/x-raw,width=1920,height=1080,framerate=$fps/1 ! videoconvert ! $ENC ! $SINK $(srcs $fps m)
 run va_$fps vacompositor name=m sink_1::xpos=1100 sink_1::ypos=600 sink_2::width=480 sink_2::height=270 ! "video/x-raw(memory:VAMemory),width=1920,height=1080,framerate=$fps/1" ! $ENC ! $SINK $(srcs $fps m)
 run gl_$fps glvideomixer name=m sink_1::xpos=1100 sink_1::ypos=600 sink_2::width=480 sink_2::height=270 ! "video/x-raw(memory:GLMemory),width=1920,height=1080,framerate=$fps/1" ! glcolorconvert ! gldownload ! $ENC ! $SINK $(srcs $fps m)
done

# --- Fuente de frecuencia variable (pantalla estática): 1 frame cada 5 s y 1 fps ---
DUR=20
S0() { echo "videotestsrc is-live=true pattern=smpte ! video/x-raw,format=BGRx,width=1920,height=1080,framerate=$1 ! queue ! m.sink_0 videotestsrc is-live=true pattern=ball ! video/x-raw,format=NV12,width=640,height=360,framerate=30/1 ! queue ! m.sink_1"; }
for rate in 1/5 1/1; do
 tag=${rate/\//_}
 run va_$tag vacompositor name=m ! "video/x-raw(memory:VAMemory),width=1920,height=1080,framerate=30/1" ! $ENC ! $SINK $(S0 $rate)
 run gl_$tag glvideomixer name=m ! "video/x-raw(memory:GLMemory),width=1920,height=1080,framerate=30/1" ! glcolorconvert ! gldownload ! $ENC ! $SINK $(S0 $rate)
 for ign in false true; do
  run cpu_${tag}_ign$ign compositor name=m ignore-inactive-pads=$ign ! video/x-raw,width=1920,height=1080,framerate=30/1 ! videoconvert ! $ENC ! $SINK $(S0 $rate)
 done
done
