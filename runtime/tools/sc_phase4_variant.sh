#!/bin/zsh
# sc_phase4_variant.sh — Fase 4 (gate/D5): sc_simcity com um subconjunto de unidades levantadas recompilado
# com outras flags (ex.: -O3, ou SC_TSO=0 só nas unidades elegíveis por D5), sem tocar no build de produção.
#
#   runtime/tools/sc_phase4_variant.sh <nome> <units.txt> "<flags extras>" [--jobs N]
#
#   <units.txt>: uma unidade por linha, relativa a src/recomp (ex.: GlassBox/GBApp/source/GBEcoGame.cpp).
#   As flags base são as de D2/produção (-O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_TSO=1 ...);
#   as extras vêm depois e vencem (-O3, -DSC_TSO=0 → redefine: use -USC_TSO -DSC_TSO=0).
#   Saída: out/phase4/variants/<nome>/{obj,libsc_recomp_game.a,cmake/sc_simcity,compile.log}. As demais unidades
#   reutilizam os .o de out/phase3/recomp-build/obj (produção, -O2 SC_TSO=1).
set -u
cd "$(dirname "$0")/../.."
NAME=$1; UNITS=$2; EXTRA=$3; shift 3
J=$(sysctl -n hw.ncpu)
[ "${1:-}" = "--jobs" ] && J=$2
PROD=out/phase3/recomp-build
V=out/phase4/variants/$NAME
CXX=${CXX:-clang++}
BASE="-arch arm64 -std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_TSO=1 -Wall -Wextra -Wpedantic -Werror -I runtime/include"
FLAGS="$BASE $EXTRA"
rm -rf "$V/obj" "$V/libsc_recomp_game.a"
mkdir -p "$V/obj"
{ $CXX --version | head -1; echo "flags: $FLAGS"; echo "unidades: $(wc -l < "$UNITS" | tr -d ' ')"; } > "$V/compile.log"
export CXX FLAGS V
t0=$(date +%s)
sed 's|^|src/recomp/|' "$UNITS" | xargs -P "$J" -n 1 sh -c '
  rel=${1#src/recomp/}; o="$V/obj/${rel%.cpp}.o"; mkdir -p "$(dirname "$o")"
  if $CXX $FLAGS -c "$1" -o "$o" 2> "$o.err"; then st=OK; else st=FALHOU; fi
  [ -s "$o.err" ] || rm -f "$o.err"
  echo "$st $1"
' _ >> "$V/compile.log"
bad=$(grep -c '^FALHOU ' "$V/compile.log"); diag=$(find "$V/obj" -name '*.err' | wc -l | tr -d ' ')
echo "variante $NAME: $(grep -c '^OK ' "$V/compile.log") ok, $bad falhou, $diag com diagnóstico, $(( $(date +%s) - t0 ))s" | tee -a "$V/compile.log"
[ "$bad" = 0 ] && [ "$diag" = 0 ] || exit 1
# objetos: produção, com os da variante no lugar
find "$PROD/obj" -name '*.o' | LC_ALL=C sort | while read -r o; do
  rel=${o#$PROD/obj/}
  if [ -f "$V/obj/$rel" ]; then echo "$V/obj/$rel"; else echo "$o"; fi
done > "$V/objects.txt"
ZERO_AR_DATE=1 libtool -static -no_warning_for_no_symbols -o "$V/libsc_recomp_game.a" -filelist "$V/objects.txt" || exit 1
cmake -S runtime -B "$V/cmake" -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_BUILD_TYPE=RelWithDebInfo \
  -DSC_RECOMP_GAME_LIB="$PWD/$V/libsc_recomp_game.a" > "$V/cmake_configure.log" 2>&1 || { tail -20 "$V/cmake_configure.log"; exit 1; }
cmake --build "$V/cmake" --target sc_simcity -j "$J" > "$V/cmake_build.log" 2>&1 || { grep -E 'error' "$V/cmake_build.log" | head; exit 1; }
if grep -q 'warning:' "$V/cmake_build.log"; then grep 'warning:' "$V/cmake_build.log" | head; exit 1; fi
echo "sc_simcity: $V/cmake/sc_simcity"
