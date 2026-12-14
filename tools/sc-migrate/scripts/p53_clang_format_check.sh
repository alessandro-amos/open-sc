#!/bin/zsh
# Passo 5.3 — confere que a árvore `emit --typed --split-by-class` já sai no formato do clang-format
# (out/phase5/typed_recomp/.clang-format): `clang-format --dry-run` arquivo por arquivo.
# `.clang-format-ignore` exclui dispatch_table.cpp (tabela D4 idêntica à do clássico).
# Uso: tools/sc-migrate/scripts/p53_clang_format_check.sh [SRC=out/phase5/typed_recomp/src_53] [JOBS=10]
set -u
cd "$(dirname "$0")/../../.."
SRC=${1:-out/phase5/typed_recomp/src_53}
J=${2:-10}
CF=/opt/homebrew/opt/llvm@22/bin/clang-format
OUT=out/phase5/typed_recomp/p53/clang_format_check.tsv
export CF
start=$(date +%s)
find "$SRC" -name '*.cpp' | LC_ALL=C sort | xargs -P "$J" -n 1 sh -c '
  n=$("$CF" --dry-run "$1" 2>&1 | grep -c "warning: code should be clang-formatted")
  echo "$n	$1"
' _ | LC_ALL=C sort -k2 > "$OUT"
end=$(date +%s)
files=$(wc -l < "$OUT" | tr -d " ")
bad=$(awk -F"\t" "\$1 > 0" "$OUT" | wc -l | tr -d " ")
viol=$(awk -F"\t" "{s += \$1} END {print s}" "$OUT")
echo "clang-format --dry-run: $files arquivos, $bad com violações ($viol violações), $((end - start))s com $J jobs"
awk -F"\t" "\$1 > 0" "$OUT" | sort -rn | head -20
