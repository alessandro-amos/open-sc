#!/bin/zsh
# Passo 5.3 — clang-tidy (checks seguros de legibilidade) sobre a árvore `emit --typed --split-by-class`.
# Uso: tools/sc-migrate/scripts/p53_clang_tidy.sh [SUBDIR=GlassBox/GBLib] [JOBS=10]
# Headers do runtime ficam fora (-header-filter=src_53); libc++ do SDK (a do LLVM do Homebrew não
# traz <float.h> transitivo para sc_fp.h).
# Saída: out/phase5/typed_recomp/p53/tidy_<subdir>.txt + resumo por check.
set -u
cd "$(dirname "$0")/../../.."
SRC=out/phase5/typed_recomp/src_53
SUB=${1:-GlassBox/GBLib}
J=${2:-10}
LLVM=/opt/homebrew/opt/llvm@22/bin
OUT=out/phase5/typed_recomp/p53/tidy_${SUB//\//_}.txt
CHECKS='-*,readability-else-after-return,readability-simplify-boolean-expr,readability-redundant-control-flow'
SDK=$(xcrun --show-sdk-path)
export LLVM CHECKS SDK
mkdir -p "$(dirname "$OUT")"
start=$(date +%s)
find "$SRC/$SUB" -name '*.cpp' | LC_ALL=C sort | xargs -P "$J" -n 1 sh -c '
  "$LLVM/clang-tidy" --quiet -checks="$CHECKS" -header-filter="src_53" "$1" -- -std=c++20 -O2 -fno-strict-aliasing -fwrapv \
    -ffp-contract=off -DSC_TSO=1 -isysroot "$SDK" -nostdinc++ -isystem "$SDK/usr/include/c++/v1" -I runtime/include 2>/dev/null
' _ > "$OUT"
end=$(date +%s)
n=$(find "$SRC/$SUB" -name '*.cpp' | wc -l | tr -d ' ')
echo "clang-tidy em $n arquivos de $SUB: $((end - start))s"
echo "achados por check:"
grep -oE '\[readability-[a-z-]+\]' "$OUT" | sort | uniq -c | sort -rn
grep -cE 'warning:|error:' "$OUT" | sed 's/^/total de diagnósticos: /'
