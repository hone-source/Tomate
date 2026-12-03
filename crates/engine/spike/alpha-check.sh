#!/bin/bash
# Mide el color final de la caja semitransparente y del vídeo WebM con alfa de la página de prueba
# compuestos sobre el fondo negro de `P` (rectángulo de CEF 800x450 en (560,315)).
# Uso: crates/engine/spike/alpha-check.sh <archivo.flv> [segundo]
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
f=$1
t=${2:-8}
out=$(mktemp -d "$root/spike-out/alpha-XXXXXX")
"$root/tools/sdk" ffmpeg -v error -y -ss "$t" -i "$f" -frames:v 1 -filter_complex \
  "[0:v]split=2[a][b];[a]crop=560:120:570:325[box];[b]crop=40:40:720:585[vid]" \
  -map "[box]" -f rawvideo -pix_fmt rgb24 "$out/box.raw" \
  -map "[vid]" -f rawvideo -pix_fmt rgb24 "$out/vid.raw"
python3 -I - "$out/box.raw" "$out/vid.raw" <<'PY'
import sys, collections
def px(path):
    d = open(path, 'rb').read()
    return [tuple(d[i:i+3]) for i in range(0, len(d), 3)]
box = [p for p in px(sys.argv[1]) if max(p) > 20]
c = collections.Counter(box).most_common(3)
print("caja semitransparente (RGB final sobre negro, más frecuentes):", c)
vid = px(sys.argv[2])
cv = collections.Counter(vid).most_common(3)
print("centro del vídeo con alfa (RGB final sobre negro, más frecuentes):", cv)
PY
rm -rf "$out"
