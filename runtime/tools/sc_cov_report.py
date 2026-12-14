#!/usr/bin/env python3
"""sc_cov_report.py — cobertura de FUNÇÕES GUEST a partir dos dumps do sc_cov (SC_COV_OUT).

Entrada:
  --map   link map do binário instrumentado (-Wl,-map; out/build-cov/sc_headless.map)
  --src   árvore levantada (src/recomp) — fonte do universo de funções (`// 0xADDR size=`) e do
          nome das funções nativas estáticas (--native-sig) de cada endereço
  dumps   um ou mais arquivos `<pc_sem_slide_hex> <hits>` (união; hits > 0 = coberto)

Atribuição: pc → símbolo do link map que o contém (só objetos de sc_recomp_game) →
  `_sc_fn_<addr>`            → addr
  `__ZL<n><nome>…` (estática) → (arquivo-fonte, nome) → addr pelo `// 0xADDR` que a precede no .cpp
Uma função guest conta como coberta se o adaptador sc_fn_<addr> OU o corpo nativo rodou (chamadas
nativo→nativo pulam o adaptador). Módulo = diretório em src/recomp (SimCity/<SCxxx>, Core/<lib>
agregado em Core, Audio_Wwise+Wwise em Wwise).

Saída: tabela por módulo em stdout (ou --md arquivo) e --json com os números.
"""
import argparse
import bisect
import json
import os
import pickle
import re
import sys
from collections import defaultdict

CACHE_VERSION = 2
ADDR_RE = re.compile(r'^// 0x([0-9a-f]+) size=')
STATIC_RE = re.compile(r'^static\s+[^()]*?\b([A-Za-z_][A-Za-z0-9_]*)\s*\(')
SCFN_DEF_RE = re.compile(r'^extern "C" void sc_fn_([0-9a-f]+)\(CpuCtx \*ctx\) \{')


def module_of(rel):
    parts = rel.split('/')
    top = parts[0]
    if top == 'SimCity' and len(parts) > 2:
        return 'SimCity/' + parts[1]
    if top in ('Audio_Wwise', 'Wwise'):
        return 'Wwise'
    if top.endswith('.cpp'):
        return '(raiz)'
    return top


def parse_src(src):
    cache = '/tmp/sc_cov_report_src.v%d.%s.pickle' % (CACHE_VERSION, os.path.abspath(src).replace('/', '_'))
    try:
        st = os.stat(cache)
        if st.st_mtime > max(os.stat(os.path.join(src, d)).st_mtime for d in os.listdir(src)):
            with open(cache, 'rb') as f:
                return pickle.load(f)
    except (OSError, EOFError, pickle.UnpicklingError, ValueError):
        pass
    funcs = {}         # addr -> (rel, module)
    statics = {}       # (basename.cpp.o, name) -> {addr} (o link map só traz o nome do membro do .a)
    for root, _, files in os.walk(src):
        if '/headers' in root[len(src):]:
            continue
        for fn in files:
            if not fn.endswith('.cpp'):
                continue
            path = os.path.join(root, fn)
            rel = os.path.relpath(path, src)
            mod = module_of(rel)
            cur = None
            with open(path, errors='replace') as f:
                for line in f:
                    if line.startswith('// 0x'):
                        m = ADDR_RE.match(line)
                        if m:
                            cur = int(m.group(1), 16)
                            funcs.setdefault(cur, (rel, mod))
                        continue
                    if cur is not None and line.startswith('static '):
                        m = STATIC_RE.match(line)
                        if m and line.rstrip().endswith('{'):
                            statics.setdefault((fn + '.o', m.group(1)), set()).add(cur)
                        continue
                    if line.startswith('extern "C" void sc_fn_') and line.rstrip().endswith('{'):
                        cur = None
    res = (funcs, statics)
    with open(cache, 'wb') as f:
        pickle.dump(res, f)
    return res


def parse_map(path):
    objs, syms = {}, []
    sec = None
    obj_re = re.compile(r'\[\s*(\d+)\]\s+(.*)')
    with open(path, errors='replace') as f:
        for line in f:
            if line.startswith('#'):
                if line.startswith('# Object files:'):
                    sec = 'o'
                elif line.startswith('# Sections:'):
                    sec = 's'
                elif line.startswith('# Symbols:'):
                    sec = 'y'
                elif line.startswith('# Dead Stripped'):
                    sec = None
                continue
            if sec == 'o':
                m = obj_re.match(line)
                if m:
                    objs[int(m.group(1))] = m.group(2).strip()
            elif sec == 'y':
                p = line.rstrip('\n').split('\t')
                if len(p) < 3:
                    continue
                m = obj_re.match(p[2])
                if not m:
                    continue
                o = objs.get(int(m.group(1)), '')
                if 'libsc_recomp_game.a(' not in o and 'sc_recomp_game.dir' not in o:
                    continue
                syms.append((int(p[0], 16), int(p[1], 16), m.group(2), o))
    syms.sort()
    return syms


def obj_key(o):
    # 'libsc_recomp_game.a(Foo.cpp.o)' ou '.../sc_recomp_game.dir/.../Foo.cpp.o' → 'Foo.cpp.o'
    if o.endswith(')') and '(' in o:
        return o[o.rindex('(') + 1:-1]
    return os.path.basename(o)


ZL_RE = re.compile(r'^__ZL(\d+)')


def resolve(sym, statics):
    name, obj = sym[2], sym[3]
    if name.startswith('_sc_fn_'):
        try:
            return int(name[7:], 16), 'adaptador'
        except ValueError:
            return None, None
    m = ZL_RE.match(name)
    if m:
        n = int(m.group(1))
        ident = name[m.end():m.end() + n]
        a = statics.get((obj_key(obj), ident))
        if a is not None and len(a) == 1:
            return next(iter(a)), 'nativo'
        if a is not None:
            return None, 'ambíguo'
    return None, None


def load_dump(path, hit):
    with open(path) as f:
        for line in f:
            p = line.split()
            if len(p) >= 2 and p[1] != '0':
                hit[int(p[0], 16)] += int(p[1])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--map', required=True)
    ap.add_argument('--src', required=True)
    ap.add_argument('--json')
    ap.add_argument('--md')
    ap.add_argument('--label', default='')
    ap.add_argument('--reachability', help='TSV de sc-analyze reachability (addr, module, live_conservative, live_offline, ...)')
    ap.add_argument('--emit-guest-addrs', help='grava endereços guest (0x...) cobertos, um por linha')
    ap.add_argument('dumps', nargs='+')
    a = ap.parse_args()

    funcs, statics = parse_src(a.src)
    syms = parse_map(a.map)
    starts = [s[0] for s in syms]
    hit = defaultdict(int)
    for d in a.dumps:
        load_dump(d, hit)

    covered = set()
    via = defaultdict(int)
    unresolved = 0
    for pc in hit:
        i = bisect.bisect_right(starts, pc) - 1
        if i < 0 or pc >= syms[i][0] + max(syms[i][1], 1):
            unresolved += 1
            continue
        addr, kind = resolve(syms[i], statics)
        if addr is None or addr not in funcs:
            unresolved += 1
            if kind == 'ambíguo':
                via['ambíguo'] += 1
            continue
        covered.add(addr)
        via[kind] += 1

    if a.emit_guest_addrs:
        with open(a.emit_guest_addrs, 'w') as f:
            for addr in sorted(covered):
                f.write('0x%x 1\n' % addr)

    live_cons = set()
    live_off = set()
    if a.reachability:
        with open(a.reachability) as f:
            for idx, line in enumerate(f):
                if idx == 0 and line.startswith('addr\t'):
                    continue
                cols = line.rstrip('\n').split('\t')
                if len(cols) >= 4:
                    ga = int(cols[0], 16)
                    if cols[2] == '1':
                        live_cons.add(ga)
                    if cols[3] == '1':
                        live_off.add(ga)

    per_mod_tot = defaultdict(int)
    per_mod_hit = defaultdict(int)
    per_mod_cons = defaultdict(int)
    per_mod_off = defaultdict(int)
    per_mod_hit_off = defaultdict(int)
    for addr, (_, mod) in funcs.items():
        per_mod_tot[mod] += 1
        if addr in live_cons:
            per_mod_cons[mod] += 1
        if addr in live_off:
            per_mod_off[mod] += 1
        if addr in covered:
            per_mod_hit[mod] += 1
            if addr in live_off:
                per_mod_hit_off[mod] += 1
    total = len(funcs)
    ncov = len(covered)
    rows = sorted(per_mod_tot, key=lambda m: -per_mod_tot[m])
    out = {
        'label': a.label, 'dumps': len(a.dumps), 'functions_total': total, 'functions_covered': ncov,
        'pct': 100.0 * ncov / total if total else 0.0, 'guards_hit': len(hit), 'guards_unresolved': unresolved,
        'hits_via': dict(via),
        'modules': {m: {'total': per_mod_tot[m], 'covered': per_mod_hit[m],
                        'pct': 100.0 * per_mod_hit[m] / per_mod_tot[m]} for m in rows},
    }
    if a.reachability:
        n_cons = sum(per_mod_cons.values())
        n_off = sum(per_mod_off.values())
        cov_in_cons = len(covered & live_cons)
        cov_in_off = len(covered & live_off)
        fn_cons = sorted(covered - live_cons)
        out['reachability'] = {
            'live_conservative': n_cons, 'live_offline': n_off,
            'covered_in_conservative': cov_in_cons,
            'pct_conservative': 100.0 * cov_in_cons / n_cons if n_cons else 0.0,
            'covered_in_offline': cov_in_off,
            'pct_offline': 100.0 * cov_in_off / n_off if n_off else 0.0,
            'false_negatives_conservative': len(fn_cons),
            'false_negatives_sample': ['0x%x' % x for x in fn_cons[:20]],
        }
        lines = [
            '%s: %d/%d total (%.2f%%) | **%d/%d vivas conservador (%.2f%%)** | **%d/%d vivas offline (%.2f%%)** | falsos negativos tree-shaking: %d' % (
                a.label or 'cobertura', ncov, total, out['pct'],
                cov_in_cons, n_cons, out['reachability']['pct_conservative'],
                cov_in_off, n_off, out['reachability']['pct_offline'], len(fn_cons)),
            '', '| módulo | total | vivas (offline) | cobertas | % total | % offline vivo |', '|---|---:|---:|---:|---:|---:|',
        ]
        for m in rows:
            po = (100.0 * per_mod_hit_off[m] / per_mod_off[m]) if per_mod_off[m] else 0.0
            lines.append('| %s | %d | %d | %d | %.2f%% | **%.2f%%** |' % (
                m, per_mod_tot[m], per_mod_off[m], per_mod_hit[m], out['modules'][m]['pct'], po))
    else:
        lines = ['%s: %d/%d funções guest cobertas (%.2f%%) — %d guards com hit (%d fora de função guest: '
                 'helpers do runtime inline)' % (a.label or 'cobertura', ncov, total, out['pct'], len(hit), unresolved),
                 '', '| módulo | funções | cobertas | % |', '|---|---:|---:|---:|']
        for m in rows:
            lines.append('| %s | %d | %d | %.2f%% |' % (m, per_mod_tot[m], per_mod_hit[m], out['modules'][m]['pct']))
    txt = '\n'.join(lines) + '\n'
    if a.md:
        with open(a.md, 'w') as f:
            f.write(txt)
    else:
        sys.stdout.write(txt)
    if a.json:
        with open(a.json, 'w') as f:
            json.dump(out, f, indent=1)


if __name__ == '__main__':
    main()
