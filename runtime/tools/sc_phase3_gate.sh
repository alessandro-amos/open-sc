#!/bin/bash
# sc_phase3_gate.sh — Gate da Fase 3 (ARCHITECTURE_AND_PLAN.md §5): 1.000 ticks de GB::cEcoGame com save
# serializado pelo próprio jogo (cEcoGame::WriteInternal) a cada 100 ticks, comparado byte a byte entre
#   sc_headless (arm64, código levantado, SC_TSO=1)  ×  sc_oracle_headless (x86_64 original sob Rosetta 2).
#
#   runtime/tools/sc_phase3_gate.sh [--city <x.egb>] [--ticks 1000] [--every 100] [--out out/phase3]
#
# Rodadas (sequenciais, para os tempos não se atrapalharem):
#   gate-oracle-1 / gate-oracle-2      pré-condição: oráculo × oráculo (MXCSR 0x1F80)
#   gate-arm64-1f80 / gate-oracle-1f80 gate com MXCSR 0x1F80
#   gate-arm64-9f80 / gate-oracle-9f80 gate com MXCSR 0x9F80 (FTZ)
# Sai com 1 em qualquer divergência (saída determinística ou qualquer checkpoint).
set -u
cd "$(dirname "$0")/../.."
CITY=/Applications/SimCity.app/Contents/Resources/SimCityData/Cities/city_1_1949944732_134646509_4226517216.egb
TICKS=1000
EVERY=100
OUT=out/phase3
ARM=out/build-arm64/sc_headless
ORA=out/build-x86_64/sc_oracle_headless
while [ $# -gt 0 ]; do
  case "$1" in
    --city) CITY="$2"; shift 2 ;;
    --ticks) TICKS="$2"; shift 2 ;;
    --every) EVERY="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "argumento desconhecido: $1" >&2; exit 2 ;;
  esac
done
for b in "$ARM" "$ORA"; do [ -x "$b" ] || { echo "falta $b" >&2; exit 2; }; done

run() { # run <bin> <dir> <mxcsr>
  local bin="$1" dir="$OUT/$2" mx="$3"
  rm -rf "$dir"; mkdir -p "$dir"
  local t0=$(date +%s)
  "$bin" --stage ecogame --deterministic --city "$CITY" --ticks "$TICKS" --checkpoint-every "$EVERY" \
         --mxcsr "$mx" --out-dir "$dir" > "$dir/stdout.txt" 2> "$dir/stderr.txt"
  local rc=$?
  echo "$2: rc=$rc ($(( $(date +%s) - t0 )) s) $(grep -E 'perf ms_por_tick' "$dir/stderr.txt" | sed 's/.*perf //')"
  return $rc
}

FAIL=0
compare() { # compare <dirA> <dirB> <rótulo>
  local a="$OUT/$1" b="$OUT/$2" n=0 same=0
  # saída determinística inteira (sem perf); os nomes das ferramentas não entram nos fatos
  if diff <(grep -v '^perf' "$a/stdout.txt") <(grep -v '^perf' "$b/stdout.txt") > "$OUT/diff_$1__$2.txt"; then
    echo "  [$3] stdout determinístico: idêntico ($(grep -vc '^perf' "$a/stdout.txt") linhas)"
  else
    echo "  [$3] stdout determinístico: DIVERGE (ver $OUT/diff_$1__$2.txt)"; FAIL=1
  fi
  for f in "$a"/checkpoint_*.egb; do
    local base=$(basename "$f")
    n=$((n + 1))
    if cmp -s "$f" "$b/$base"; then same=$((same + 1)); else echo "  [$3] $base: DIVERGE"; FAIL=1; fi
  done
  echo "  [$3] checkpoints byte a byte: $same/$n idênticos"
}

run "$ORA" gate-oracle-1 0x1F80 || FAIL=1
run "$ORA" gate-oracle-2 0x1F80 || FAIL=1
run "$ARM" gate-arm64-1f80 0x1F80 || FAIL=1
run "$ORA" gate-oracle-1f80 0x1F80 || FAIL=1
run "$ARM" gate-arm64-9f80 0x9F80 || FAIL=1
run "$ORA" gate-oracle-9f80 0x9F80 || FAIL=1

echo "comparações:"
compare gate-oracle-1 gate-oracle-2 "oráculo×oráculo 0x1F80"
compare gate-arm64-1f80 gate-oracle-1f80 "arm64×oráculo 0x1F80"
compare gate-arm64-9f80 gate-oracle-9f80 "arm64×oráculo 0x9F80"
[ $FAIL -eq 0 ] && echo "GATE: OK" || echo "GATE: FALHOU"
exit $FAIL
