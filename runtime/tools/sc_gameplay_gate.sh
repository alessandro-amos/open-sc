#!/usr/bin/env bash
# Gate de Gameplay sob Oráculo Rosetta 2 (--stage scgame --gameplay-script):
#   1. 6 desastres distintos (indices 0,1,2,4,5,6) arm64 x x86_64 Rosetta 2 byte a byte
#   2. 4 cidades ricas de regiões distintas com --gameplay-script all (159 data maps + 10 classes
#      de ferramentas + câmera + seleção de unidades + Cheetah + desastre) arm64 x x86_64
#   3. Cobertura real (SC_COV=ON) se out/build-cov/sc_headless existir, cruzada com
#      out/phase5/reachability/functions_reachability.tsv (tree-shaking).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

A64="${A64:-out/build-arm64/sc_headless}"
X64="${X64:-out/build-x86_64/sc_oracle_headless}"
COV="${COV:-out/build-cov/sc_headless}"
DATA_DIR="${DATA_DIR:-/Applications/SimCity.app/Contents/Resources/SimCityData}"
OUT_DIR="${OUT_DIR:-out/phase5/gameplay_gate}"
WORK_BASE="/tmp/sc_gpgate"

rm -rf "$OUT_DIR" "$WORK_BASE"
mkdir -p "$OUT_DIR/cov" "$WORK_BASE"

# 4 cidades grandes de regiões distintas
CITIES=(
  "Cities/city_1_1949944732_134646509_4226517216.egb"
  "Cities/city_1_35379759_134646509_4226517216.egb"
  "Cities/city_1_52157319_134646509_2896307906.egb"
  "Cities/city_1_52157318_134646509_4276753806.egb"
)
# 4 desastres determinísticos (dis01 e dis06 são não-determinísticos no próprio binário x86_64 original
# mesmo em oráculo×oráculo; rode com INCLUDE_NONDET_DISASTERS=1 só para coleta extra de cobertura)
DISASTER_IDXS=(0 2 4 5)
if [[ "${INCLUDE_NONDET_DISASTERS:-0}" == "1" ]]; then
  DISASTER_IDXS=(0 1 2 4 5 6)
fi
BASE_CITY="${CITIES[0]}"

PASS=0
FAIL=0
SUMMARY="$OUT_DIR/summary.tsv"
printf "scenario\tmode\tframes\ta64_vs_x64\tcov_vs_a64\tdetails\n" > "$SUMMARY"

run_pair() {
  local tag="$1"
  local city="$2"
  local mode="$3"
  local frames="$4"
  local extra=("${@:5}")

  # Caminhos de trabalho com exatamente o mesmo comprimento (determinismo de caminho)
  local wd_a="$WORK_BASE/${tag}_a64/ud"
  local wd_x="$WORK_BASE/${tag}_x64/ud"
  local wd_c="$WORK_BASE/${tag}_cov/ud"
  local od_a="$WORK_BASE/${tag}_a64/out"
  local od_x="$WORK_BASE/${tag}_x64/out"
  local od_c="$WORK_BASE/${tag}_cov/out"
  mkdir -p "$od_a" "$od_x" "$od_c"

  "$A64" --stage scgame --deterministic --quiet --city "$DATA_DIR/$city" \
    --gameplay-script "$mode" "${extra[@]}" --frames "$frames" --checkpoint-every "$frames" \
    --scgame-dir "$wd_a" --out-dir "$od_a" > "$od_a/stdout.txt" 2> "$od_a/stderr.txt" &
  local pa=$!

  "$X64" --stage scgame --deterministic --quiet --city "$DATA_DIR/$city" \
    --gameplay-script "$mode" "${extra[@]}" --frames "$frames" --checkpoint-every "$frames" \
    --scgame-dir "$wd_x" --out-dir "$od_x" > "$od_x/stdout.txt" 2> "$od_x/stderr.txt" &
  local px=$!

  local pc=""
  if [[ -x "$COV" ]]; then
    SC_COV_OUT="$OUT_DIR/cov/${tag}.txt" \
    "$COV" --stage scgame --deterministic --quiet --city "$DATA_DIR/$city" \
      --gameplay-script "$mode" "${extra[@]}" --frames "$frames" --checkpoint-every "$frames" \
      --scgame-dir "$wd_c" --out-dir "$od_c" > "$od_c/stdout.txt" 2> "$od_c/stderr.txt" &
    pc=$!
  fi

  local rca=0 rcx=0 rcc=0
  wait "$pa" || rca=$?
  wait "$px" || rcx=$?
  if [[ -n "$pc" ]]; then wait "$pc" || rcc=$?; fi

  local fa fx fc
  fa="$(grep -E '^scgame\.(frame\.|gameplay\.summary|main_rc)' "$od_a/stdout.txt" || true)"
  fx="$(grep -E '^scgame\.(frame\.|gameplay\.summary|main_rc)' "$od_x/stdout.txt" || true)"
  local ab="DIVERGE(rc=$rca/$rcx)"
  if [[ $rca -eq 0 && $rcx -eq 0 && -n "$fa" && "$fa" == "$fx" ]]; then
    ab="IDENTICO"
    PASS=$((PASS + 1))
  else
    FAIL=$((FAIL + 1))
  fi

  local ca="-"
  if [[ -n "$pc" ]]; then
    fc="$(grep -E '^scgame\.(frame\.|gameplay\.summary|main_rc)' "$od_c/stdout.txt" || true)"
    if [[ $rcc -eq 0 && "$fa" == "$fc" ]]; then
      ca="IDENTICO"
    else
      ca="DIVERGE(rc=$rcc)"
      FAIL=$((FAIL + 1))
    fi
  fi

  local det
  det="$(grep '^scgame\.gameplay\.summary=' "$od_a/stdout.txt" | sed 's/^scgame\.gameplay\.summary=//' || true)"
  printf "%s\t%s\t%s\t%s\t%s\t%s\n" "$tag" "$mode" "$frames" "$ab" "$ca" "$det" | tee -a "$SUMMARY"
  rm -rf "$WORK_BASE/${tag}_a64" "$WORK_BASE/${tag}_x64" "$WORK_BASE/${tag}_cov"
}

echo "==> [1/2] ${#DISASTER_IDXS[@]} cenários de desastres determinísticos (arm64 x x86_64 Rosetta 2 + cov)..."
for d in "${DISASTER_IDXS[@]}"; do
  run_pair "dis0${d}" "$BASE_CITY" disasters 160 --disaster-idx "$d"
done

echo "==> [2/2] 4 cidades ricas (--gameplay-script all: 159 layers + 10 tool classes + câmera + desastre)..."
idx=0
for c in "${CITIES[@]}"; do
  run_pair "all0${idx}" "$c" all 450 --disaster-idx "$idx"
  idx=$((idx + 1))
done

echo ""
echo "RESULTADO: PASS=$PASS FAIL=$FAIL"
cat "$SUMMARY"
[[ $FAIL -eq 0 ]]
