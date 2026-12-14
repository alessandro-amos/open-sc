#!/bin/bash
# sc_multi_city_gate.sh — Fase 5 / Fortaleza de verificação: corpus multi-cidade (C1) + ações GlassBox (C2)
# + roundtrip LoadGame(checkpoint) (C4) contra o oráculo Rosetta 2 (P0-1 da auditoria adversária).
#
#   runtime/tools/sc_multi_city_gate.sh [--out out/phase5/multi_city] [--jobs 4] [--ticks 1000] [--every 250]
#                                       [--cities 20] [--big 5] [--cov-bin out/build-cov/sc_headless]
#                                       [--select-only] [--no-c2] [--no-c4]
#
# C1  20 cidades estratificadas das 284 .egb de SimCityData/Cities (tamanho: mín, p5, p10, p25, p35, p50, p60,
#     p75, p85, p90, p95, p98, máx; a cidade do gate da Fase 3 e a irmã city_0 dela; o resto cobre regiões
#     (3º campo do nome) ainda não escolhidas, alternando city_0/city_1). Cada cidade: --ticks (1.000) com
#     checkpoint a cada --every (250) em MXCSR 0x1F80, nos dois lados; as --big (5) maiores também em 0x9F80.
# C2  as mesmas 20 cidades com --script-actions (CreateUnit/DestroyUnit/RefFromUnitSlot… nos ticks 50/150/300/500),
#     nos dois lados.
# C4  LoadGame(checkpoint_000500) numa execução nova → 500 ticks → roundtrip_001000, nos dois lados; compara com
#     o checkpoint_001000 da rodada contínua (e roundtrip_000500 com checkpoint_000500: load→save idempotente).
# Cobertura: com --cov-bin, cada rodada arm64 roda de novo no binário instrumentado (SC_COV_OUT por rodada) e os
#     checkpoints dele têm de ser idênticos aos do binário normal (controle de fidelidade da instrumentação).
#
# Critério: arm64 × oráculo idênticos (stdout determinístico sem perf + todo checkpoint byte a byte) em C1/C2/C4
# e 9F80. O C4 "contínuo × roundtrip" é MEDIDO e relatado (pode divergir: estado fora do save), não reprova o gate.
# Saída: <out>/summary.tsv (uma linha por cidade), <out>/runs.tsv (uma por rodada), <out>/gate.txt.
set -u
cd "$(dirname "$0")/../.."
REPO=$(pwd)
OUT=out/phase5/multi_city
JOBS=4
TICKS=1000
EVERY=250
NCITIES=20
NBIG=5
COVBIN=""
SELECT_ONLY=0
DO_C2=1
DO_C4=1
ARM=out/build-arm64/sc_headless
ORA=out/build-x86_64/sc_oracle_headless
CITIES_DIR=/Applications/SimCity.app/Contents/Resources/SimCityData/Cities
GATE_CITY=city_1_1949944732_134646509_4226517216.egb
while [ $# -gt 0 ]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --jobs) JOBS="$2"; shift 2 ;;
    --ticks) TICKS="$2"; shift 2 ;;
    --every) EVERY="$2"; shift 2 ;;
    --cities) NCITIES="$2"; shift 2 ;;
    --big) NBIG="$2"; shift 2 ;;
    --cov-bin) COVBIN="$2"; shift 2 ;;
    --arm) ARM="$2"; shift 2 ;;
    --ora) ORA="$2"; shift 2 ;;
    --select-only) SELECT_ONLY=1; shift ;;
    --no-c2) DO_C2=0; shift ;;
    --no-c4) DO_C4=0; shift ;;
    *) echo "argumento desconhecido: $1" >&2; exit 2 ;;
  esac
done
for b in "$ARM" "$ORA"; do [ -x "$b" ] || { echo "falta $b" >&2; exit 2; }; done
[ -z "$COVBIN" ] || [ -x "$COVBIN" ] || { echo "falta $COVBIN" >&2; exit 2; }
[ $TICKS -ge 1000 ] || [ $DO_C4 -eq 0 ] || { echo "C4 precisa de --ticks >= 1000" >&2; exit 2; }
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

# ---- 1. seleção estratificada (determinística) -----------------------------------------------------------
python3 -I - "$CITIES_DIR" "$GATE_CITY" "$NCITIES" "$NBIG" "$OUT/cities.tsv" <<'PY'
import os, sys
d, gate, n, nbig, out = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
files = sorted(f for f in os.listdir(d) if f.endswith('.egb'))
size = {f: os.path.getsize(os.path.join(d, f)) for f in files}
order = sorted(files, key=lambda f: (size[f], f))
rank = {f: i for i, f in enumerate(order)}
region = lambda f: f.split('_')[2]
variant = lambda f: f.split('_')[1]
pick, why = [], {}
def add(f, w):
    if f not in why:
        pick.append(f); why[f] = w
for p in [0, .05, .10, .25, .35, .50, .60, .75, .85, .90, .95, .98, 1.0]:
    add(order[min(len(order) - 1, round(p * (len(order) - 1)))], 'min' if p == 0 else 'max' if p == 1 else f'p{round(p*100):02d}')
add(gate, 'gate(fase3)')
sib = gate.replace('city_1_', 'city_0_', 1)
if sib in size: add(sib, 'city_0(irmã do gate)')
regions = sorted(set(region(f) for f in files), key=lambda r: (-sum(region(f) == r for f in files), r))
alt = 0
while len(pick) < n:
    progressed = False
    for r in regions:
        if len(pick) >= n: break
        if r in {region(f) for f in pick}: continue
        cand = [f for f in order if region(f) == r and variant(f) == str(alt % 2)] or [f for f in order if region(f) == r]
        add(cand[len(cand) // 2], f'região {r}'); alt += 1; progressed = True
    if not progressed:
        for f in order[::max(1, len(order) // n)]:
            if len(pick) >= n: break
            add(f, 'complemento')
big = set(sorted(pick, key=lambda f: (-size[f], f))[:nbig])
with open(out, 'w') as o:
    o.write('idx\tcity\tbytes\tsize_rank\tregion\tvariant\tstratum\tbig9f80\n')
    for i, f in enumerate(sorted(pick, key=lambda f: (size[f], f))):
        o.write(f'{i:02d}\t{f}\t{size[f]}\t{rank[f] + 1}/{len(order)}\t{region(f)}\tcity_{variant(f)}\t{why[f]}\t{int(f in big)}\n')
print(f'{len(pick)} cidades selecionadas de {len(files)} (regiões: {len({region(f) for f in pick})}/{len(regions)}; '
      f'bytes {min(size[f] for f in pick)}..{max(size[f] for f in pick)}; mediana do bundle {size[order[len(order)//2]]})')
PY
[ $? -eq 0 ] || exit 2
column -t -s $'\t' "$OUT/cities.tsv"
[ $SELECT_ONLY -eq 1 ] && exit 0

# ---- 2. rodadas --------------------------------------------------------------------------------------------
# job: <id>|<bin>|<dir>|<args…>   (o diretório recebe stdout.txt/stderr.txt/rc)
JOBS1="$OUT/jobs_phase1.txt"; JOBS2="$OUT/jobs_phase2.txt"; : > "$JOBS1"; : > "$JOBS2"
add_job() { echo "$1|$2|$3|$4" >> "$5"; }
while IFS=$'\t' read -r idx city bytes srank region variant stratum big; do
  [ "$idx" = idx ] && continue
  c="$CITIES_DIR/$city"
  base="--stage ecogame --deterministic --city $c --ticks $TICKS --checkpoint-every $EVERY"
  for side in arm64 oracle cov; do
    case $side in arm64) bin=$ARM ;; oracle) bin=$ORA ;; cov) bin=$COVBIN; [ -n "$bin" ] || continue ;; esac
    add_job "$idx.c1.1f80.$side" "$bin" "$OUT/runs/$idx/c1_1f80_$side" "$base --mxcsr 0x1F80" "$JOBS1"
    [ "$big" = 1 ] && add_job "$idx.c1.9f80.$side" "$bin" "$OUT/runs/$idx/c1_9f80_$side" "$base --mxcsr 0x9F80" "$JOBS1"
    [ $DO_C2 -eq 1 ] && add_job "$idx.c2.1f80.$side" "$bin" "$OUT/runs/$idx/c2_1f80_$side" "$base --mxcsr 0x1F80 --script-actions" "$JOBS1"
    if [ $DO_C4 -eq 1 ]; then
      src="$OUT/runs/$idx/c1_1f80_$side/checkpoint_000500.egb"
      add_job "$idx.c4.1f80.$side" "$bin" "$OUT/runs/$idx/c4_1f80_$side" \
        "--stage ecogame --deterministic --city $src --ticks 500 --checkpoint-every 500 --checkpoint-prefix roundtrip --tick-offset 500 --mxcsr 0x1F80" "$JOBS2"
    fi
  done
done < "$OUT/cities.tsv"

run_job() { # stdin: linha de job
  IFS='|' read -r id bin dir args <<< "$1"
  rm -rf "$dir"; mkdir -p "$dir"
  local t0=$(date +%s)
  # shellcheck disable=SC2086
  SC_COV_OUT="$dir/coverage_pcs.txt" "$bin" $args --out-dir "$dir" > "$dir/stdout.txt" 2> "$dir/stderr.txt"
  local rc=$?
  echo "$rc $(( $(date +%s) - t0 ))" > "$dir/rc"
  echo "$id rc=$rc $(( $(date +%s) - t0 ))s $(grep -o 'perf ms_por_tick=[0-9.]*' "$dir/stderr.txt" | sed 's/perf //')"
}
export -f run_job
T0=$(date +%s)
echo "fase 1: $(wc -l < "$JOBS1" | tr -d ' ') rodadas (C1 + 9F80 + C2), $JOBS em paralelo"
tr '\n' '\0' < "$JOBS1" | xargs -0 -n 1 -P "$JOBS" bash -c 'run_job "$1"' _ | tee "$OUT/phase1.log"
if [ -s "$JOBS2" ]; then
  echo "fase 2: $(wc -l < "$JOBS2" | tr -d ' ') rodadas (C4 roundtrip)"
  tr '\n' '\0' < "$JOBS2" | xargs -0 -n 1 -P "$JOBS" bash -c 'run_job "$1"' _ | tee "$OUT/phase2.log"
fi
WALL=$(( $(date +%s) - T0 ))

# ---- 3. comparação + summary.tsv -------------------------------------------------------------------------
python3 -I - "$OUT" "$TICKS" "$EVERY" "$WALL" "$DO_C2" "$DO_C4" "${COVBIN:+1}" <<'PY'
import gzip, os, sys, glob, re
out, ticks, every, wall, do_c2, do_c4, cov = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5] == '1', sys.argv[6] == '1', sys.argv[7] == '1'
def facts(d):
    p = os.path.join(d, 'stdout.txt')
    if not os.path.exists(p): return None
    return [l.rstrip('\n') for l in open(p) if not l.startswith('perf')]
def fact(d, k):
    for l in facts(d) or []:
        if l.startswith(k + '='): return l.split('=', 1)[1]
    return ''
def rc(d):
    try: return int(open(os.path.join(d, 'rc')).read().split()[0])
    except Exception: return -1
def perf(d, k):
    try:
        m = re.search(r'perf ' + k + r'=([0-9.]+)', open(os.path.join(d, 'stderr.txt')).read())
        return float(m.group(1)) if m else float('nan')
    except Exception: return float('nan')
def raw(p):
    b = open(p, 'rb').read()
    return gzip.decompress(b) if b[:2] == b'\x1f\x8b' else b
def ndiff(a, b):
    n = min(len(a), len(b))
    if a[:n] == b[:n]: return abs(len(a) - len(b))
    import itertools
    return sum(x != y for x, y in zip(a, b)) + abs(len(a) - len(b))
def ckpts(d, pfx='checkpoint'):
    return sorted(os.path.basename(f) for f in glob.glob(os.path.join(d, pfx + '_*.egb')))
def same_dirs(a, b, pfx='checkpoint'):
    fa, fb = facts(a), facts(b)
    if fa is None or fb is None or rc(a) != 0 or rc(b) != 0: return False, 0, 0, 'rodada falhou'
    names = ckpts(a, pfx)
    eq = sum(1 for f in names if os.path.exists(os.path.join(b, f)) and open(os.path.join(a, f), 'rb').read() == open(os.path.join(b, f), 'rb').read())
    ok = fa == fb and eq == len(names) and len(names) > 0 and names == ckpts(b, pfx)
    why = '' if ok else ('stdout difere' if fa != fb else 'checkpoint difere')
    return ok, eq, len(names), why
cities = [l.rstrip('\n').split('\t') for l in open(os.path.join(out, 'cities.tsv'))][1:]
rows, runs, fails = [], [], []
tot = {'pairs': 0, 'pairs_ok': 0, 'ckpt': 0, 'ckpt_ok': 0}
for idx, city, nbytes, srank, region, variant, stratum, big in cities:
    R = lambda k: os.path.join(out, 'runs', idx, k)
    a, o = R('c1_1f80_arm64'), R('c1_1f80_oracle')
    def pair(k, pfx='checkpoint'):
        x, y = R(k + '_arm64'), R(k + '_oracle')
        if not os.path.isdir(x): return 'n/a'
        ok, eq, n, why = same_dirs(x, y, pfx)
        tot['pairs'] += 1; tot['pairs_ok'] += ok; tot['ckpt'] += n; tot['ckpt_ok'] += eq
        runs.append((idx, k, rc(x), rc(y), eq, n, 'IDENTICO' if ok else 'DIVERGE: ' + why))
        if not ok: fails.append(f'{idx} {city} {k}: {why}')
        return f'{"OK" if ok else "DIVERGE"} {eq}/{n}'
    c1 = pair('c1_1f80')
    c9 = pair('c1_9f80') if big == '1' else 'n/a'
    c2 = pair('c2_1f80') if do_c2 else 'n/a'
    # bytes modificados (descomprimidos) entre checkpoints da rodada arm64
    diffs, raw_len = [], 0
    names = ckpts(a)
    try:
        prev = None
        for f in names:
            cur = raw(os.path.join(a, f)); raw_len = len(cur)
            if prev is not None: diffs.append(ndiff(prev, cur))
            prev = cur
        d0 = ndiff(raw(os.path.join(a, names[0])), raw(os.path.join(a, names[-1]))) if names else 0
    except Exception as e:
        d0 = -1
    c2delta = 'n/a'
    if do_c2 and os.path.exists(os.path.join(R('c2_1f80_arm64'), names[-1] if names else 'x')):
        c2delta = str(ndiff(raw(os.path.join(a, names[-1])), raw(os.path.join(R('c2_1f80_arm64'), names[-1]))))
    c4 = c4cont = c4idem = 'n/a'
    if do_c4:
        c4 = pair('c4_1f80', 'roundtrip')
        parts = []
        for side in ('arm64', 'oracle'):
            cont, rt = os.path.join(R('c1_1f80_' + side), 'checkpoint_001000.egb'), os.path.join(R('c4_1f80_' + side), 'roundtrip_001000.egb')
            c5, r5 = os.path.join(R('c1_1f80_' + side), 'checkpoint_000500.egb'), os.path.join(R('c4_1f80_' + side), 'roundtrip_000500.egb')
            if os.path.exists(cont) and os.path.exists(rt):
                nd = ndiff(raw(cont), raw(rt))
                idem = open(c5, 'rb').read() == open(r5, 'rb').read()
                parts.append((side, nd, idem))
        c4cont = ' '.join(f'{s}:{"IGUAL" if nd == 0 else f"{nd}B"}' for s, nd, _ in parts)
        c4idem = ' '.join(f'{s}:{"sim" if i else "NÃO"}' for s, _, i in parts)
    cov_ok = 'n/a'
    if cov:
        cdir = R('c1_1f80_cov')
        if os.path.isdir(cdir):
            names_c = ckpts(cdir)
            same = names_c == names and all(open(os.path.join(a, f), 'rb').read() == open(os.path.join(cdir, f), 'rb').read() for f in names)
            cov_ok = f'{"IDENTICO" if same else "DIFERE"} {len(names_c)}'
            if not same: fails.append(f'{idx} {city} cov: checkpoints do binário instrumentado diferem do normal')
    rows.append([idx, city, nbytes, srank, region, variant, stratum,
                 fact(a, 'ecogame.loaded.unit_slots'), fact(a, 'ecogame.loaded.valid_unit_slots'), fact(a, 'ecogame.loaded.maps'),
                 fact(a, 'ecogame.loaded.simticks'), str(ticks), str(raw_len),
                 ','.join(map(str, diffs)), str(d0), f'{perf(a, "ms_por_tick"):.2f}', f'{perf(o, "ms_por_tick"):.2f}',
                 f'{perf(a, "ecogame_load_ms"):.0f}', c1, c9, c2, c2delta, c4, c4cont, c4idem, cov_ok])
hdr = ['idx', 'city', 'egb_bytes', 'size_rank', 'region', 'variant', 'stratum', 'unit_slots', 'valid_units', 'maps',
       'loaded_simticks', 'ticks', 'raw_bytes', f'diff_bytes_per_{every}t', 'diff_bytes_0_to_last', 'arm64_ms_tick',
       'oracle_ms_tick', 'arm64_load_ms', 'c1_1f80_arm64_vs_x86', 'c1_9f80_arm64_vs_x86', 'c2_script_arm64_vs_x86',
       'c2_vs_c1_bytes_at_last', 'c4_roundtrip_arm64_vs_x86', 'c4_roundtrip_vs_continuous', 'c4_load_save_idempotent', 'cov_bin_vs_arm64']
with open(os.path.join(out, 'summary.tsv'), 'w') as f:
    f.write('\t'.join(hdr) + '\n')
    for r in rows: f.write('\t'.join(r) + '\n')
with open(os.path.join(out, 'runs.tsv'), 'w') as f:
    f.write('idx\trun\trc_arm64\trc_x86\tckpt_equal\tckpt_total\tresult\n')
    for r in runs: f.write('\t'.join(map(str, r)) + '\n')
verdict = 'OK' if not fails and tot['pairs'] and tot['pairs'] == tot['pairs_ok'] else 'FALHOU'
txt = [f'pares arm64×x86_64 idênticos: {tot["pairs_ok"]}/{tot["pairs"]}', f'checkpoints byte a byte: {tot["ckpt_ok"]}/{tot["ckpt"]}',
       f'tempo de parede: {wall} s', f'GATE MULTI-CIDADE: {verdict}'] + ['  ' + x for x in fails]
open(os.path.join(out, 'gate.txt'), 'w').write('\n'.join(txt) + '\n')
print('\n'.join(txt))
sys.exit(0 if verdict == 'OK' else 1)
PY
