#!/bin/bash
# Comprueba en un FLV de salida si el rectángulo de CEF (800x450 en (560,315)) es uniforme: compara
# un píxel de su esquina superior izquierda con uno de la inferior derecha en cada frame.
# Uso: crates/engine/spike/tear-check.sh <archivo.flv>
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
f=$1
out=$(mktemp -d "$root/spike-out/tear-XXXXXX")
"$root/tools/sdk" ffmpeg -v error -y -i "$f" -filter_complex \
  "[0:v]split[a][b];[a]crop=2:2:580:335[ta];[b]crop=2:2:1338:743[tb]" \
  -map "[ta]" -f rawvideo -pix_fmt rgb24 "$out/a.raw" \
  -map "[tb]" -f rawvideo -pix_fmt rgb24 "$out/b.raw"
python3 -I - "$out/a.raw" "$out/b.raw" <<'PY'
import sys
a = open(sys.argv[1], 'rb').read()
b = open(sys.argv[2], 'rb').read()
step = 12  # 2x2 píxeles RGB por frame
n = min(len(a), len(b)) // step
mixed = 0
for i in range(n):
    pa = a[i*step:i*step+3]
    pb = b[i*step:i*step+3]
    if max(abs(x - y) for x, y in zip(pa, pb)) > 40:
        mixed += 1
print(f"frames={n} con la esquina superior e inferior de distinto color (tolerancia 40)={mixed}")
PY
rm -rf "$out"
