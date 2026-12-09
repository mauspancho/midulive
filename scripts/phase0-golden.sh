#!/bin/bash
# Referencia de comportamiento de la fase 0: guarda la salida actual de la app para
# comprobar, tras cada tarea del refactor, que no ha cambiado nada.
#
#   ./scripts/phase0-golden.sh <dir>             escribe en <dir> un PNG por variante y packets.txt
#   ./scripts/phase0-golden.sh --compare <a> <b> sale con 0 si <a> y <b> son idénticos
#
# Cada variante ejecuta `midulive --selftest --secs 3 --snapshot <dir>/X.png` con la
# build release. No usa --demo-config: ese flag sólo escribe un perfil y termina sin
# renderizar. Tampoco existe --flv: el selftest siempre graba un MP4 (en
# $TMPDIR/midulive-selftest) y packets.txt guarda, por variante, la huella de esa grabación:
# códec y resolución del vídeo, códec del audio y número de paquetes de cada pista (ffprobe).
#
# Determinismo (medido con dos ejecuciones sin cambios): los PNG son idénticos byte a
# byte y se comparan con cmp. Los MP4 NO: su sha256 y su tamaño varían entre ejecuciones
# (el encoder de hardware y los tiempos de captura), así que no se comparan por hash.
# Tampoco el número de paquetes, que oscila unos pocos de una ejecución a otra: por eso
# --compare exige códec, resolución y pistas idénticos, y paquetes con diferencia <= max(TOL, 5% del mayor,
# redondeado hacia arriba): los paquetes miden la duración real de la grabación, que depende
# de la carga de la máquina, así que un margen absoluto es demasiado estrecho. Se aplica por
# pista y por variante, no al total.
#
# Ojo: la huella de la grabación no distingue main, hevc ni vertical (todas salen en
# hevc 1280x720), así que quienes llevan el peso de la comparación son los PNG.
#
# La variante chat captura sus dos PNG antes de grabar, con la columna de mensajes ya
# quieta (el selftest espera a que el preview deje de cambiar), así que no depende del
# reloj ni de la carga. Aun así, conviene lanzar los golden sin compilaciones ni otras
# cargas pesadas en paralelo: los paquetes de las grabaciones sí varían con ella.
#
# <dir>, <a> y <b> relativos se resuelven desde el directorio donde se invoca el script.
set -euo pipefail
command -v ffprobe >/dev/null || { echo "hace falta ffprobe (brew install ffmpeg)" >&2; exit 1; }
# Rutas de los argumentos, resueltas antes de saltar a la raíz del repo.
abs() { case $1 in /*) printf '%s\n' "$1" ;; *) printf '%s/%s\n' "$PWD" "$1" ;; esac; }
args=()
for arg in "$@"; do
  case $arg in --compare) args+=("$arg") ;; *) args+=("$(abs "$arg")") ;; esac
done
set -- ${args[@]+"${args[@]}"}
cd "$(dirname "$0")/.."

TOL=3
BIN=target/release/midulive
REC_DIR="${TMPDIR:-/tmp}/midulive-selftest"

# nombre:flags de cada variante
VARIANTS=(
  "main:"
  "vertical:--vertical --preview-vertical"
  "effects:--effects"
  "countdown:--countdown"
  "chat:--chat 500"
  "hevc:--hevc"
)

if [ "${1:-}" = "--compare" ]; then
  [ $# -eq 3 ] || { echo "uso: $0 --compare <a> <b>" >&2; exit 2; }
  a=$2 b=$3
  status=0
  for v in "${VARIANTS[@]}"; do
    name=${v%%:*}
    # El PNG principal es obligatorio en ambos lados.
    for d in "$a" "$b"; do
      [ -s "$d/$name.png" ] || { echo "falta $d/$name.png"; status=1; }
    done
    [ -s "$a/$name.png" ] && [ -s "$b/$name.png" ] && { cmp "$a/$name.png" "$b/$name.png" || status=1; }
    # El selftest también guarda -antes.png con --chat: opcional, pero si está en un
    # lado tiene que estar (y ser igual) en el otro.
    if [ -e "$a/$name-antes.png" ] || [ -e "$b/$name-antes.png" ]; then
      cmp "$a/$name-antes.png" "$b/$name-antes.png" || status=1
    fi
    # Cada variante necesita su pista de vídeo en packets.txt de ambos lados.
    for d in "$a" "$b"; do
      grep -q "^$name .*,video," "$d/packets.txt" 2>/dev/null || { echo "falta vídeo de $name en $d/packets.txt"; status=1; }
    done
  done
  for d in "$a" "$b"; do
    [ -s "$d/packets.txt" ] || { echo "packets.txt vacío o ausente en $d"; status=1; }
  done
  [ $status -eq 0 ] || exit $status
  paste -d'|' "$a/packets.txt" "$b/packets.txt" | awk -F'|' -v tol=$TOL '
    {
      n = split($1, x, ","); m = split($2, y, ",")
      ok = (n == m)
      for (i = 1; ok && i < n; i++) if (x[i] != y[i]) ok = 0
      if (ok) {
        d = x[n] - y[n]; if (d < 0) d = -d
        mx = (x[n] > y[n]) ? x[n] : y[n]
        lim = int(mx * 0.05); if (lim < mx * 0.05) lim++   # ceil(5% del mayor)
        if (lim < tol) lim = tol
        if (d > lim) ok = 0
      }
      if (!ok) { print "packets.txt difiere: " $1 " <> " $2; bad = 1 }
    }
    END { exit bad }' || status=1
  [ "$(wc -l < "$a/packets.txt")" -eq "$(wc -l < "$b/packets.txt")" ] || { echo "packets.txt: distinto número de líneas"; status=1; }
  [ $status -eq 0 ] && echo "idénticos"
  exit $status
fi

[ $# -eq 1 ] || { echo "uso: $0 <dir> | --compare <a> <b>" >&2; exit 2; }
out=$1
mkdir -p "$out"
out=$(cd "$out" && pwd)

cargo build --release --locked

# Perfil aislado para no tocar el real.
export MIDULIVE_CONFIG_DIR
MIDULIVE_CONFIG_DIR=$(mktemp -d)
trap 'rm -rf "$MIDULIVE_CONFIG_DIR"' EXIT

: > "$out/packets.txt"
for v in "${VARIANTS[@]}"; do
  name=${v%%:*}
  flags=${v#*:}
  rm -rf "$REC_DIR"
  rm -f "$out/$name".png "$out/$name"-antes.png
  echo "== $name"
  # shellcheck disable=SC2086
  "$BIN" --selftest --secs 3 $flags --snapshot "$out/$name.png" | tee "$out/$name.log"
  rec=$(sed -n 's/^ARCHIVO //p' "$out/$name.log" | tail -1)
  rm -f "$out/$name.log"
  [ -s "$out/$name.png" ] || { echo "FALLO: $name no escribió $out/$name.png" >&2; exit 1; }
  [ -f "$rec" ] || { echo "FALLO: $name no produjo grabación" >&2; exit 1; }
  # Una línea por pista: variante, tipo, códec, resolución y paquetes. Se ordena para
  # que no dependa del orden de las pistas.
  ffprobe -v error -count_packets -show_entries stream=codec_type,codec_name,width,height,nb_read_packets \
    -of csv=p=0 "$rec" | sort | sed "s/^/$name /" > "$out/$name.fp"
  grep -q ',video,' "$out/$name.fp" || { echo "FALLO: ffprobe no devolvió la pista de vídeo de $name" >&2; exit 1; }
  cat "$out/$name.fp" >> "$out/packets.txt"
  rm -f "$out/$name.fp"
done
