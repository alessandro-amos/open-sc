#!/bin/bash
# sc_scgame_gate.sh — Onda 2A / C3 (auditoria P0-2): o JOGO COMPLETO (camada SC::) headless contra o oráculo
# Rosetta 2. Para cada cidade roda, em paralelo,
#   a  out/build-arm64/sc_headless        --stage scgame (código levantado, arm64)
#   b  out/build-x86_64/sc_oracle_headless --stage scgame (__text ORIGINAL x86_64 sob Rosetta 2)
#   c  out/build-cov/sc_headless           --stage scgame (arm64 instrumentado SC_COV; opcional, --cov-bin)
#   r  out/build-arm64/sc_headless         repetição do lado a (opcional, --repeat: determinismo run-to-run)
# com os MESMOS argumentos (D9: --deterministic, relógio +1/60 s por troca de buffer, 1 CPU, hints fixos) e
# --scgame-dir de MESMO comprimento (<work>/<idx>/<a|b|c|r>/ud: o comprimento do caminho da userdata muda o
# estado do jogo). Critério: os fatos determinísticos (stdout/_summary.tsv sem perf: carga da cidade, estado
# por checkpoint, SimTicks/unidades, SHA-256 do save do GB::cEcoGame da cidade ativa, relógio D9, MXCSR) e TODO checkpoint .egb byte a byte iguais entre a×b (e c×a, r×a). Os contadores de
# chamadas GL/áudio são TELEMETRIA (perf.scgame_gl_*; <out>/runs/<idx>/<lado>/checkpoint_f*_imports.tsv): dependem
# do streaming assíncrono de recursos e diferem até oráculo × oráculo (medido), então não entram no critério.
#
#   runtime/tools/sc_scgame_gate.sh [--out out/phase5/wave2a/scgame] [--work /tmp/sc_scg_gate]
#        [--frames 300] [--every 50] [--cities "03 05 12"] [--cov-bin out/build-cov/sc_headless] [--repeat]
#        [--jobs 3]
#
# --cities: índices de out/phase5/multi_city/cities.tsv (seleção estratificada C1) ou nomes city_*.egb.
# Saída: <out>/summary.tsv (uma linha por cidade), <out>/gate.txt, <out>/runs/<idx>/<lado>/ (stdout, stderr,
# _summary.tsv, _checkpoints.tsv, checkpoint_f*.egb e, no lado c, coverage_pcs.txt).
set -u
cd "$(dirname "$0")/../.."
OUT=out/phase5/wave2a/scgame
WORK=/tmp/sc_scg_gate
FRAMES=300
EVERY=50
CITIES="03"
COVBIN=""
REPEAT=0
JOBS=3
ARM=out/build-arm64/sc_headless
ORA=out/build-x86_64/sc_oracle_headless
CITIES_TSV=out/phase5/multi_city/cities.tsv
while [ $# -gt 0 ]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --work) WORK="$2"; shift 2 ;;
    --frames) FRAMES="$2"; shift 2 ;;
    --every) EVERY="$2"; shift 2 ;;
    --cities) CITIES="$2"; shift 2 ;;
    --cov-bin) COVBIN="$2"; shift 2 ;;
    --repeat) REPEAT=1; shift ;;
    --jobs) JOBS="$2"; shift 2 ;;
    --arm) ARM="$2"; shift 2 ;;
    --ora) ORA="$2"; shift 2 ;;
    *) echo "argumento desconhecido: $1" >&2; exit 2 ;;
  esac
done
for b in "$ARM" "$ORA"; do [ -x "$b" ] || { echo "falta $b" >&2; exit 2; }; done
[ -z "$COVBIN" ] || [ -x "$COVBIN" ] || { echo "falta $COVBIN" >&2; exit 2; }
mkdir -p "$OUT/runs" "$WORK"

city_of() { # índice ou nome → nome do .egb
  case "$1" in
    city_*) echo "$1" ;;
    *) awk -F'\t' -v i="$1" '$1 == i { print $2 }' "$CITIES_TSV" ;;
  esac
}

run_side() { # idx lado binário cidade [env]
  local idx=$1 side=$2 bin=$3 city=$4
  local od="$OUT/runs/$idx/$side" wd="$WORK/$idx/$side/ud"
  rm -rf "$od"; mkdir -p "$od" "$(dirname "$wd")"
  local t0=$(date +%s)
  if [ "$side" = c ]; then
    SC_COV_OUT="$od/coverage_pcs.txt" "$bin" --stage scgame --deterministic --city "Cities/$city" --frames "$FRAMES" \
      --checkpoint-every "$EVERY" --scgame-dir "$wd" --out-dir "$od" > "$od/stdout.txt" 2> "$od/stderr.txt"
  else
    "$bin" --stage scgame --deterministic --city "Cities/$city" --frames "$FRAMES" \
      --checkpoint-every "$EVERY" --scgame-dir "$wd" --out-dir "$od" > "$od/stdout.txt" 2> "$od/stderr.txt"
  fi
  echo "rc=$? wall_s=$(( $(date +%s) - t0 ))" > "$od/rc.txt"
}

facts() { grep -v '^perf\.' "$1"/*_summary.tsv 2>/dev/null; }

compare() { # dirA dirB → IDENTICO | DIVERGE(<motivo>)
  local A=$1 B=$2
  grep -q '^rc=0 ' "$A/rc.txt" || { echo "FALHA(rc $(cut -d' ' -f1 "$A/rc.txt") em $(basename "$A"))"; return; }
  grep -q '^rc=0 ' "$B/rc.txt" || { echo "FALHA(rc $(cut -d' ' -f1 "$B/rc.txt") em $(basename "$B"))"; return; }
  if ! diff -q <(facts "$A") <(facts "$B") > /dev/null; then
    echo "DIVERGE(fatos: $(diff <(facts "$A") <(facts "$B") | grep '^[<>]' | head -1 | cut -c1-120))"; return
  fi
  local n=0
  for f in "$A"/checkpoint_f*.egb; do
    [ -e "$f" ] || continue
    cmp -s "$f" "$B/$(basename "$f")" || { echo "DIVERGE(save $(basename "$f"))"; return; }
    n=$((n + 1))
  done
  echo "IDENTICO($n saves)"
}

printf 'idx\tcity\tframes\ta_vs_b\tc_vs_a\tr_vs_a\tcity_ready_frame\tfinal_simticks\tfinal_valid_units\tgl_calls\tgl_draws\tarm64_s\tx86_64_s\tcov_s\n' > "$OUT/summary.tsv"
T0=$(date +%s)
n_ok=0; n_total=0
for idx in $CITIES; do
  city=$(city_of "$idx")
  [ -n "$city" ] || { echo "cidade desconhecida: $idx" >&2; exit 2; }
  echo "[scgame-gate] $idx $city: frames=$FRAMES every=$EVERY" >&2
  run_side "$idx" a "$ARM" "$city" &
  run_side "$idx" b "$ORA" "$city" &
  [ -n "$COVBIN" ] && run_side "$idx" c "$COVBIN" "$city" &
  [ $REPEAT -eq 1 ] && run_side "$idx" r "$ARM" "$city" &
  wait
  R="$OUT/runs/$idx"
  ab=$(compare "$R/a" "$R/b")
  ca="-"; [ -n "$COVBIN" ] && ca=$(compare "$R/a" "$R/c")
  ra="-"; [ $REPEAT -eq 1 ] && ra=$(compare "$R/a" "$R/r")
  last=$(grep '^scgame.frame\.' "$R/a/stdout.txt" | tail -1)
  ready=$(sed -n 's/^scgame.city_ready_frame=//p' "$R/a/stdout.txt")
  st=$(echo "$last" | sed -n 's/.*simticks=\([0-9]*\).*/\1/p')
  vu=$(echo "$last" | sed -n 's/.*valid_units=\([0-9]*\).*/\1/p')
  gl=$(awk -F'\t' '$1 == "perf.scgame_gl_calls" { printf "%d", $2 }' "$R/a/sc_headless_summary.tsv")
  gd=$(awk -F'\t' '$1 == "perf.scgame_gl_draws" { printf "%d", $2 }' "$R/a/sc_headless_summary.tsv")
  wa=$(sed -n 's/.*wall_s=//p' "$R/a/rc.txt"); wb=$(sed -n 's/.*wall_s=//p' "$R/b/rc.txt"); wc="-"
  [ -n "$COVBIN" ] && wc=$(sed -n 's/.*wall_s=//p' "$R/c/rc.txt")
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$idx" "$city" "$FRAMES" "$ab" "$ca" "$ra" "$ready" "$st" "$vu" "$gl" "$gd" "$wa" "$wb" "$wc" >> "$OUT/summary.tsv"
  n_total=$((n_total + 1))
  ok=1
  case "$ab" in IDENTICO*) ;; *) ok=0 ;; esac
  case "$ca" in IDENTICO*|-) ;; *) ok=0 ;; esac
  case "$ra" in IDENTICO*|-) ;; *) ok=0 ;; esac
  [ $ok -eq 1 ] && n_ok=$((n_ok + 1))
  echo "[scgame-gate] $idx: a×b=$ab c×a=$ca r×a=$ra (cidade pronta no frame $ready, simticks $st)" >&2
done
{
  echo "sc_scgame_gate: $(date '+%Y-%m-%d %H:%M:%S') frames=$FRAMES every=$EVERY cidades=$n_total wall_s=$(( $(date +%s) - T0 ))"
  echo "arm64=$ARM oracle=$ORA cov=${COVBIN:--} repeat=$REPEAT"
  column -t -s $'\t' "$OUT/summary.tsv"
  if [ $n_ok -eq $n_total ]; then echo "RESULTADO: PASSOU ($n_ok/$n_total cidades: arm64 × oráculo x86_64 idênticos)"; else echo "RESULTADO: FALHOU ($n_ok/$n_total)"; fi
} | tee "$OUT/gate.txt"
[ $n_ok -eq $n_total ]
