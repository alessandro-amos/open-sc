#!/usr/bin/env python3
"""Resumo da rodada TSan de D5 (Fase 4): relatos por tipo/módulo/função e cobertura de funções por unidade.

  sc_phase4_tsan_summary.py <out-dir> <sc_simcity TSan>

Entradas em <out-dir>: tsan_report.txt (TSan log_path), coverage_pcs.txt ("pc hit", sc_tsan_cov.cpp),
fn_units.txt ("sc_fn_<addr> <unidade>", sc_phase4_tsan.sh).
Saídas: tsan_summary.txt, coverage_units.tsv (unidade, funções, executadas, %, relatos, elegível D5).
"""
import bisect, collections, os, re, subprocess, sys

out, binary = sys.argv[1], sys.argv[2]
rep_path = os.path.join(out, 'tsan_report.txt')
text = open(rep_path, errors='replace').read() if os.path.exists(rep_path) else ''

fn_unit = {}
fu = os.path.join(out, 'fn_units.txt')
if os.path.exists(fu):
    for line in open(fu):
        p = line.split()
        if len(p) == 2: fn_unit[p[0]] = p[1]

def unit_of(fn):
    if fn in fn_unit: return 'recomp/' + fn_unit[fn]
    return None

def module_of(frame):
    """Módulo de um frame do relatório: unidade levantada, ou arquivo-fonte/biblioteca do runtime."""
    m = re.search(r' (sc_fn_[0-9a-f]+)', frame)
    if m:
        return unit_of(m.group(1)) or 'recomp/?', m.group(1)
    m = re.search(r'#\d+ (.+?) (/\S+?):(\d+)', frame)
    if m:
        repo = os.path.abspath(os.path.join(out, "..", "..", ".."))
        path = m.group(2)
        return (os.path.relpath(path, repo) if path.startswith(repo) else os.path.basename(path)), m.group(1)
    m = re.search(r'#\d+ (.+?) \((\S+?)\+0x', frame)
    if m:
        return m.group(2), m.group(1)
    return '?', frame.strip()

blocks = [b for b in re.split(r'\n(?===================\n)', text) if 'WARNING: ThreadSanitizer' in b]
kinds = collections.Counter(); by_mod = collections.Counter(); by_pair = collections.Counter()
units_with_reports = collections.Counter()
lines_out = []
for b in blocks:
    k = re.search(r'WARNING: ThreadSanitizer: ([^\(\n]+)', b).group(1).strip()
    kinds[k] += 1
    # 1º frame de cada pilha de acesso (Write/Read/Previous ...) e da pilha principal
    tops = []
    for sec in re.split(r'\n  (?=(?:Write|Read|Previous|Atomic|Location|Mutex|Thread|Stack|As if))', b):
        fr = re.findall(r'\n\s+#0 [^\n]+', '\n' + sec.split('\n', 1)[-1]) if '\n' in sec else []
        if fr and not sec.startswith(('Location', 'Mutex', 'Thread')):
            # primeiro frame que não é interceptor do TSan
            frames = re.findall(r'\n\s+(#\d+ [^\n]+)', '\n' + sec.split('\n', 1)[-1])
            pick = next((f for f in frames if 'libclang_rt.tsan' not in f and '__tsan' not in f and '__interceptor' not in f), frames[0] if frames else '')
            tops.append(module_of(pick))
    mods = sorted(set(m for m, _ in tops))
    for m in mods: by_mod[m] += 1
    for m in mods:
        if m.startswith('recomp/'): units_with_reports[m[len('recomp/'):]] += 1
    by_pair[(k, ' | '.join(f'{m}:{f}' for m, f in tops[:2]))] += 1

# ---- cobertura ----
cov = {}
cp = os.path.join(out, 'coverage_pcs.txt')
if os.path.exists(cp) and fn_unit:
    syms = []
    for line in subprocess.run(['nm', '-n', '--defined-only', binary], capture_output=True, text=True).stdout.splitlines():
        p = line.split()
        if len(p) == 3 and p[1] in 'tT':
            syms.append((int(p[0], 16), p[2][1:] if p[2].startswith('_') else p[2]))
    addrs = [a for a, _ in syms]
    hit_fn = {}
    for line in open(cp):
        pc_s, h = line.split()
        pc = int(pc_s, 16)
        i = bisect.bisect_right(addrs, pc) - 1
        if i < 0: continue
        name = syms[i][1]
        if name.startswith('sc_fn_'):
            hit_fn[name] = hit_fn.get(name, 0) | int(h)
    per_unit = collections.defaultdict(lambda: [0, 0])
    for fn, u in fn_unit.items():
        per_unit[u][0] += 1
        if hit_fn.get(fn): per_unit[u][1] += 1
    cov = per_unit

with open(os.path.join(out, 'coverage_units.tsv'), 'w') as f:
    f.write('unidade\tfuncoes\texecutadas\tpct\trelatos_tsan\telegivel_D5\n')
    rows = sorted(cov.items(), key=lambda kv: (-(kv[1][1] / kv[1][0] if kv[1][0] else 0), kv[0]))
    for u, (n, h) in rows:
        pct = 100.0 * h / n if n else 0.0
        r = units_with_reports.get(u, 0)
        f.write(f'{u}\t{n}\t{h}\t{pct:.1f}\t{r}\t{"sim" if pct >= 90.0 and r == 0 else "não"}\n')

tot_fn = sum(v[0] for v in cov.values()); tot_hit = sum(v[1] for v in cov.values())
eligible = [u for u, (n, h) in cov.items() if n and 100.0 * h / n >= 90.0 and units_with_reports.get(u, 0) == 0]
with open(os.path.join(out, 'tsan_summary.txt'), 'w') as f:
    def w(s=''):
        print(s); f.write(s + '\n')
    w(f'relatos TSan: {len(blocks)}')
    for k, c in kinds.most_common(): w(f'  {c:5d}  {k}')
    w('por módulo (1º frame fora do TSan de cada pilha de acesso):')
    for m, c in by_mod.most_common(40): w(f'  {c:5d}  {m}')
    w('pares (tipo, acesso atual | acesso anterior), mais frequentes:')
    for (k, p), c in by_pair.most_common(40): w(f'  {c:5d}  {k}: {p}')
    if cov:
        w(f'cobertura: {tot_hit}/{tot_fn} funções levantadas executadas ({100.0 * tot_hit / max(1, tot_fn):.2f}%), '
          f'{len(cov)} unidades; ≥ 90%: {sum(1 for n, h in cov.values() if n and h / n >= 0.9)}; '
          f'unidades com relato: {len(units_with_reports)}; elegíveis a SC_TSO=0 (D5): {len(eligible)}')
        for u in sorted(eligible): w(f'  elegível: {u} ({cov[u][1]}/{cov[u][0]})')
