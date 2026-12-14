#!/bin/zsh
# sc_phase4_tsan.sh — Fase 4 (D5): rodada TSan do cenário de janela + cobertura de funções por unidade.
#
#   runtime/tools/sc_phase4_tsan.sh [--skip-game] [--skip-runtime] [--seconds 10] [--jobs N] [--out DIR]
#
# 1. Compila TODO o código levantado (src/recomp, 1.619 .cpp) com as flags de D2 +
#      -DSC_MEM_PLAIN=1 -fsanitize=thread -fsanitize-coverage=func,trace-pc-guard,pc-table
#    em <out>/recomp-obj → <out>/libsc_recomp_game_tsan.a (o build de produção fica intocado).
# 2. Configura o runtime em <out>/cmake com -fsanitize=thread -DSC_MEM_PLAIN=1 em TODOS os alvos (sc_runtime,
#    sc_loader, sc_shims, sc_shims_gl_real, sc_audio_sdl3, sc_ui_overlay, sc_manual_window, sc_simcity) e o
#    sc_tsan_cov.o (sem TSan) no link; constrói só sc_simcity.
# 3. Roda o cenário: --city <ref> --hidden --silent-audio --flythrough-seconds S (relatório TSan completo em
#    <out>/tsan_report.txt, cobertura em <out>/coverage_pcs.txt). Sob TSan o jogo roda a ~1 fps e a carga
#    síncrona leva ~90 s: o percurso começa no fim da carga (cGameUI::IsLoadingFinalized) + settle escalado
#    (--flythrough-slow-ms 20000 --flythrough-settle 20 --flythrough-load-timeout 1200).
# 4. Resume: relatos por módulo/função (tsan_summary.txt) e cobertura por unidade (coverage_units.tsv).
set -u
setopt null_glob
cd "$(dirname "$0")/../.."
REPO=$PWD
OUT=$REPO/out/phase4/tsan-build
SECS=10
J=$(sysctl -n hw.ncpu)
SKIP_GAME=0
SKIP_RT=0
CITY=Cities/city_1_1949944732_134646509_4226517216.egb
while [ $# -gt 0 ]; do
  case $1 in
    --skip-game) SKIP_GAME=1 ;;
    --skip-runtime) SKIP_RT=1 ;;
    --seconds) SECS=$2; shift ;;
    --jobs) J=$2; shift ;;
    --out) OUT=$2; shift ;;
    --city) CITY=$2; shift ;;
    *) echo "opção desconhecida: $1" >&2; exit 2 ;;
  esac
  shift
done
mkdir -p "$OUT"
CXX=${CXX:-clang++}
TSAN_FLAGS="-fsanitize=thread -DSC_MEM_PLAIN=1"
GAME_FLAGS="-arch arm64 -std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off $TSAN_FLAGS -fsanitize-coverage=func,trace-pc-guard,pc-table -Wall -Wextra -Wpedantic -Werror -I runtime/include"

# ---- 1. jogo ----
if [ $SKIP_GAME = 0 ]; then
  rm -rf "$OUT/recomp-obj" "$OUT/libsc_recomp_game_tsan.a"
  mkdir -p "$OUT/recomp-obj"
  LOG=$OUT/compile_game.log
  { $CXX --version | head -1; echo "flags: $GAME_FLAGS"; echo "jobs: $J"; } > "$LOG"
  find src/recomp -name '*.cpp' -print0 | xargs -0 ls -S > "$OUT/sources.txt"
  export CXX GAME_FLAGS OUT
  t0=$(date +%s)
  xargs -P "$J" -n 1 sh -c '
    rel=${1#src/recomp/}; o="$OUT/recomp-obj/${rel%.cpp}.o"; mkdir -p "$(dirname "$o")"
    if $CXX $GAME_FLAGS -c "$1" -o "$o" 2> "$o.err"; then st=OK; else st=FALHOU; fi
    [ -s "$o.err" ] || rm -f "$o.err"
    echo "$st $1"
  ' _ < "$OUT/sources.txt" >> "$LOG"
  ok=$(grep -c '^OK ' "$LOG"); bad=$(grep -c '^FALHOU ' "$LOG"); diag=$(find "$OUT/recomp-obj" -name '*.err' | wc -l | tr -d ' ')
  echo "jogo TSan: $ok ok, $bad falhou, $diag com diagnóstico, $(( $(date +%s) - t0 ))s" | tee -a "$LOG"
  [ "$bad" = 0 ] && [ "$diag" = 0 ] || exit 1
  find "$OUT/recomp-obj" -name '*.o' | LC_ALL=C sort > "$OUT/objects.txt"
  ZERO_AR_DATE=1 libtool -static -no_warning_for_no_symbols -o "$OUT/libsc_recomp_game_tsan.a" -filelist "$OUT/objects.txt" || exit 1
  # sc_fn_<addr> → unidade (.cpp relativo a src/recomp)
  while read -r o; do
    u=${o#$OUT/recomp-obj/}; u=${u%.o}.cpp
    nm -U -j "$o" 2>/dev/null | grep '^_sc_fn_' | sed "s|^_||; s|\$| $u|"
  done < "$OUT/objects.txt" > "$OUT/fn_units.txt"
  echo "funções levantadas mapeadas: $(wc -l < "$OUT/fn_units.txt" | tr -d ' ')"
fi

# ---- 2. runtime + sc_simcity ----
if [ $SKIP_RT = 0 ]; then
  $CXX -arch arm64 -std=c++20 -O2 -c runtime/tools/sc_tsan_cov.cpp -o "$OUT/sc_tsan_cov.o" || exit 1
  cmake -S runtime -B "$OUT/cmake" -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_BUILD_TYPE=RelWithDebInfo \
    -DCMAKE_C_FLAGS="$TSAN_FLAGS" -DCMAKE_CXX_FLAGS="$TSAN_FLAGS" \
    -DCMAKE_EXE_LINKER_FLAGS="-fsanitize=thread $OUT/sc_tsan_cov.o" \
    -DSC_RECOMP_GAME_LIB="$OUT/libsc_recomp_game_tsan.a" > "$OUT/cmake_configure.log" 2>&1 || { tail -20 "$OUT/cmake_configure.log"; exit 1; }
  cmake --build "$OUT/cmake" --target sc_simcity -j "$J" > "$OUT/cmake_build.log" 2>&1 || { grep -E 'error|warning' "$OUT/cmake_build.log" | head -20; exit 1; }
  if grep -q -E 'warning:' "$OUT/cmake_build.log"; then echo "avisos no build TSan:"; grep -E 'warning:' "$OUT/cmake_build.log" | head; exit 1; fi
fi

# ---- 3. cenário ----
BIN=$OUT/cmake/sc_simcity
UDD=$OUT/userdata
rm -f "$OUT"/tsan_report.txt "$OUT"/tsan_report.txt.* "$OUT/coverage_pcs.txt"
t0=$(date +%s)
TSAN_OPTIONS="log_path=$OUT/tsan_report.txt halt_on_error=0 report_signal_unsafe=0 history_size=4 second_deadlock_stack=1 io_sync=0" \
SC_TSAN_COV_OUT="$OUT/coverage_pcs.txt" \
  "$BIN" --user-data-dir "$UDD" --city "$CITY" --hidden --silent-audio --flythrough-seconds "$SECS" \
         --flythrough-dir "$OUT/shots" --flythrough-slow-ms 20000 --flythrough-settle 20 --flythrough-load-timeout 1200 \
         > "$OUT/run.out" 2> "$OUT/run.err"
rc=$?
echo "cenário TSan: rc=$rc em $(( $(date +%s) - t0 ))s"
# o TSan grava tsan_report.txt.<pid>
: > "$OUT/tsan_report.txt"
for f in "$OUT"/tsan_report.txt.*; do cat "$f" >> "$OUT/tsan_report.txt"; rm -f "$f"; done
grep -E '^flythrough\.(started|completed|frames|fps_avg|gl_errors)' "$OUT/run.out"

# ---- 4. resumo ----
python3 -I "$REPO/runtime/tools/sc_phase4_tsan_summary.py" "$OUT" "$BIN"
