#!/bin/bash
# Mide el desfase A/V de una grabación con marcadores (destello de vídeo + pitido de audio que
# arrancan a la vez cada segundo): compara el primer frame blanco del recuadro de marcadores con el
# comienzo del siguiente pitido, tal como los ve ffmpeg en el archivo.
# Uso: crates/engine/spike/sync-check.sh <archivo.flv>
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
f=$1
out=$(mktemp -d "$root/spike-out/sync-XXXXXX")
"$root/tools/sdk" ffmpeg -v error -y -i "$f" -an \
    -vf "crop=100:100:210:105,signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=$out/v.txt" \
    -f null - 
"$root/tools/sdk" ffmpeg -v info -i "$f" -vn -af "silencedetect=noise=-30dB:d=0.3" -f null - 2> "$out/a.txt" || true
python3 -I - "$out/v.txt" "$out/a.txt" <<'PY'
import re, sys, statistics
flash = []
pts = None
prev_white = False
for line in open(sys.argv[1]):
    m = re.search(r"pts_time:([0-9.]+)", line)
    if m:
        pts = float(m.group(1))
    m = re.search(r"YAVG=([0-9.]+)", line)
    if m and pts is not None:
        white = float(m.group(1)) > 128
        if white and not prev_white:
            flash.append(pts)
        prev_white = white
onsets = [float(m.group(1)) for m in re.finditer(r"silence_end: ([0-9.]+)", open(sys.argv[2]).read())]
pairs = []
for t in flash:
    cand = [o for o in onsets if -0.5 < o - t < 0.5]
    if cand:
        pairs.append((t, min(cand, key=lambda o: abs(o - t)) - t))
print(f"destellos={len(flash)} pitidos={len(onsets)} emparejados={len(pairs)}")
if pairs:
    d = [p[1] * 1000 for p in pairs]
    k = max(1, len(d) // 5)
    print(f"desfase audio−vídeo (ms): media={statistics.mean(d):.1f} mín={min(d):.1f} máx={max(d):.1f} desv={statistics.pstdev(d):.1f}")
    print(f"  primeros {k}: {statistics.mean(d[:k]):.1f} ms; últimos {k}: {statistics.mean(d[-k:]):.1f} ms; variación={statistics.mean(d[-k:]) - statistics.mean(d[:k]):+.1f} ms en {pairs[-1][0] - pairs[0][0]:.0f} s")
PY
rm -rf "$out"
