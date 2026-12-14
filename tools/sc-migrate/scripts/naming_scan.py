#!/usr/bin/env python3
"""Fase 5 / naming v2 — varredura única e determinística de `src/recomp/` (já anotado pelo 5.1).

Para cada função levantada extrai:
  * chamadas diretas (`call 0x...`) e chamadas virtuais anotadas (`// vcall slot N: <sig>`);
  * em métodos de classe (banner `// [5.1] classe X`): cada acesso `/* this+0xNN: T */` com
    leitura/escrita, imediatos, origem em parâmetro (rsi/rdx/.../xmm), retorno do método, vcalls
    feitas sobre o valor lido, passagem do valor (ou do endereço, via `lea`) a chamadas diretas,
    e uma janela curta de asm;
  * a listagem asm inteira dos métodos curtos (≤ 24 instruções).

Saída: um JSON por arquivo-fonte em <out>/scan/, mais <out>/scan_index.json. Sem rede; só stdlib.
Uso: python3 naming_scan.py [--recomp src/recomp] [--out out/phase5/naming_v2] [--jobs 10]
"""
import argparse
import glob
import json
import os
import re
import sys
from multiprocessing import Pool

RE_HDR = re.compile(r'^// 0x([0-9a-f]+) size=0x([0-9a-f]+) "(.*)"$')
RE_SIG = re.compile(r'^// \[5\.1\] assinatura: (.*)$')
RE_CLS = re.compile(r'^// \[5\.1\] classe (.+?)(?: \(sizeof=0x[0-9a-f]+\))? \| metodo (\w+)(.*)$')
RE_FN = re.compile(r'^extern "C" void sc_fn_([0-9a-f]+)\(CpuCtx \*ctx\) \{$')
RE_INSN = re.compile(r'^    \{ // 0x([0-9a-f]+): (.*)$')
RE_VCALL = re.compile(r'^\s+// vcall slot (\d+) \(\+0x[0-9a-f]+\): (.*)$')
RE_COMMENT = re.compile(r' /\* (.*?) \*/')
RE_THIS = re.compile(r'^this\+(-?0x[0-9a-f]+): (.*)$')
RE_MEM = re.compile(r'^(?:(byte|word|dword|qword|xmmword|ymmword|tbyte|fword) ptr )?\[([a-z0-9]+)(?:([+-])(0x[0-9a-f]+|\d+))?\]$')
RE_IMM = re.compile(r'^-?(?:0x[0-9a-f]+|\d+)$')

R64 = {}
for full, alts in {
    'rax': 'eax ax al ah', 'rbx': 'ebx bx bl bh', 'rcx': 'ecx cx cl ch', 'rdx': 'edx dx dl dh',
    'rsi': 'esi si sil', 'rdi': 'edi di dil', 'rbp': 'ebp bp bpl', 'rsp': 'esp sp spl',
}.items():
    R64[full] = full
    for a in alts.split():
        R64[a] = full
for i in range(8, 16):
    for suf in ('', 'd', 'w', 'b'):
        R64[f'r{i}{suf}'] = f'r{i}'
for i in range(16):
    R64[f'xmm{i}'] = f'xmm{i}'
    R64[f'ymm{i}'] = f'xmm{i}'
VOLATILE = {'rax', 'rcx', 'rdx', 'rsi', 'rdi', 'r8', 'r9', 'r10', 'r11'} | {f'xmm{i}' for i in range(16)}
INT_ARGS = ['rdi', 'rsi', 'rdx', 'rcx', 'r8', 'r9']
NO_WRITE_OP0 = {'cmp', 'test', 'push', 'call', 'jmp', 'ucomiss', 'ucomisd', 'comiss', 'comisd', 'bt', 'ret', 'nop',
                'ptest', 'vucomiss', 'vucomisd'}
MOVES = {'mov', 'movss', 'movsd', 'movaps', 'movups', 'movapd', 'movupd', 'movq', 'movd', 'movdqa', 'movdqu',
         'movzx', 'movsx', 'movsxd', 'movlps', 'movhps', 'movlpd', 'movhpd', 'cvtss2sd', 'cvtsd2ss', 'cvtsi2ss',
         'cvtsi2sd', 'cvttss2si', 'cvttsd2si', 'lddqu', 'movabs'}
READ_ONLY = {'cmp', 'test', 'ucomiss', 'ucomisd', 'comiss', 'comisd', 'bt', 'push', 'ptest'}
RMW = {'add', 'sub', 'and', 'or', 'xor', 'inc', 'dec', 'neg', 'not', 'shl', 'shr', 'sar', 'sal', 'rol', 'ror',
       'adc', 'sbb', 'xadd', 'xchg', 'cmpxchg', 'bts', 'btr', 'btc'}
SHORT_FN = 24


def split_asm(asm):
    asm = asm.strip()
    lock = False
    if asm.startswith('lock '):
        lock = True
        asm = asm[5:]
    for pfx in ('rep ', 'repe ', 'repne '):
        if asm.startswith(pfx):
            asm = asm[len(pfx):]
    parts = asm.split(' ', 1)
    mn = parts[0]
    ops = [o.strip() for o in parts[1].split(', ')] if len(parts) > 1 else []
    return mn, ops, lock


def reg_of(op):
    return R64.get(op)


def parse_function(lines):
    """lines: corpo (linhas) de uma função; devolve lista de instruções (addr, asm, comments, vcall)."""
    insns = []
    for l in lines:
        m = RE_INSN.match(l)
        if m:
            rest = m.group(2)
            comments = RE_COMMENT.findall(rest)
            i = rest.find(' /* ')
            asm = rest[:i] if i >= 0 else rest
            insns.append([int(m.group(1), 16), asm, comments, None])
            continue
        m = RE_VCALL.match(l)
        if m and insns:
            insns[-1][3] = (int(m.group(1)), m.group(2))
    return insns


def call_target(asm):
    mn, ops, _ = split_asm(asm)
    if mn in ('call', 'jmp') and len(ops) == 1 and re.fullmatch(r'0x[0-9a-f]+', ops[0]):
        return int(ops[0], 16)
    return None


def analyze(fn):
    insns = fn['insns']
    calls = []
    vcalls = []
    for a, asm, com, vc in insns:
        t = call_target(asm)
        if t is not None and split_asm(asm)[0] == 'call':
            calls.append(t)
        if vc:
            vcalls.append(vc[1])
    out = {'addr': fn['addr'], 'name': fn['name'], 'sig': fn['sig'], 'cls': fn['cls'], 'kind': fn['kind'],
           'sret': fn['sret'], 'n': len(insns), 'calls': calls, 'vcalls': vcalls}
    # Tail calls diretos (`jmp 0x...` fora da função) contam como chamada.
    lo, hi = fn['addr'], fn['addr'] + fn['size']
    for a, asm, com, vc in insns:
        t = call_target(asm)
        if t is not None and split_asm(asm)[0] == 'jmp' and not (lo <= t < hi):
            calls.append(t)
    if not fn['cls']:
        return out
    # Bases que carregam `this` (as anotadas pelo 5.1 nesta função).
    this_bases = set()
    for a, asm, com, vc in insns:
        if any(RE_THIS.match(c) for c in com):
            mn, ops, _ = split_asm(asm)
            for op in ops:
                mm = RE_MEM.match(op)
                if mm:
                    this_bases.add(mm.group(2))
    accesses = []
    arg_regs = INT_ARGS[2:] if fn['sret'] else INT_ARGS[1:]
    # Registrador → parâmetro de origem ainda intacto (propagado por `mov r, r`; `call` mata voláteis).
    origin = {r: ('int', i) for i, r in enumerate(arg_regs)}
    origin.update({f'xmm{i}': ('float', i) for i in range(8)})
    for idx, (a, asm, com, vc) in enumerate(insns):
        mn, ops, lock = split_asm(asm)
        th = None
        for c in com:
            m = RE_THIS.match(c)
            if m:
                th = (int(m.group(1), 16) if not m.group(1).startswith('-') else -int(m.group(1)[1:], 16), m.group(2))
        if th is None and mn == 'lea' and len(ops) == 2:
            mm = RE_MEM.match(ops[1])
            if mm and mm.group(2) in this_bases and mm.group(4) and mm.group(3) == '+':
                th = (int(mm.group(4), 0), None)
        if th is not None:
            off, ty = th
            memi = None
            for k, op in enumerate(ops):
                if RE_MEM.match(op):
                    memi = k
            if mn == 'lea':
                kind = 'A'
            elif mn in ('call', 'jmp'):
                kind = 'X'  # ponteiro de função/callback lido e chamado
            elif mn.startswith('set') or mn in ('stosb', 'stosd'):
                kind = 'W'
            elif mn in READ_ONLY:
                kind = 'R'
            elif mn in RMW and memi == 0:
                kind = 'RW'
            elif mn in MOVES or mn.startswith('cmov') or mn.startswith('cvt'):
                kind = 'W' if memi == 0 else 'R'
            else:
                kind = 'W' if (memi == 0 and len(ops) >= 2) else 'R'
            imm = None
            for k, op in enumerate(ops):
                if k != memi and RE_IMM.match(op):
                    imm = op
            src_param = None
            if kind == 'W' and memi == 0 and len(ops) == 2:
                r = reg_of(ops[1])
                if r and r in origin:
                    src_param = origin[r]
            acc = {'off': off, 'a': a, 'k': kind, 'asm': asm, 'ty': ty}
            if lock:
                acc['lock'] = 1
            if imm is not None:
                acc['imm'] = imm
            if src_param:
                acc['param'] = src_param
            # Acompanhamento do valor lido (ou do endereço, lea) nas próximas instruções.
            track = set()
            if kind in ('R', 'A') and memi == 1 and len(ops) == 2:
                r = reg_of(ops[0])
                if r:
                    track.add(r)
            vptr_regs = set()
            vcs, passed, ret, after = [], [], False, []
            for j in range(idx + 1, min(idx + 15, len(insns))):
                a2, asm2, com2, vc2 = insns[j]
                mn2, ops2, _ = split_asm(asm2)
                if len(after) < 3:
                    after.append(asm2 + ''.join(f' /* {c} */' for c in com2 if not c.startswith('this+')) +
                                 (f'  // vcall {vc2[1]}' if vc2 else ''))
                if not track and not vptr_regs:
                    if len(after) >= 3:
                        break
                    continue
                if mn2 == 'ret':
                    if any(t in ('rax', 'xmm0') for t in track):
                        ret = True
                    break
                if mn2 == 'call':
                    t = call_target(asm2)
                    hit = False
                    if vc2 and len(ops2) == 1:
                        mm = RE_MEM.match(ops2[0])
                        if mm and mm.group(2) in vptr_regs:
                            vcs.append(vc2[1])
                            hit = True
                    if t is not None:
                        for pos, r in enumerate(INT_ARGS):
                            if r in track:
                                passed.append((pos, t))
                    elif vc2 and not hit:
                        for pos, r in enumerate(INT_ARGS):
                            if r in track:
                                passed.append((pos, 'v:' + vc2[1]))
                    break
                if mn2 == 'jmp':
                    t = call_target(asm2)
                    if t is not None and not (lo <= t < hi):
                        for pos, r in enumerate(INT_ARGS):
                            if r in track:
                                passed.append((pos, t))
                    elif vc2 and len(ops2) == 1:
                        mm = RE_MEM.match(ops2[0])
                        if mm and mm.group(2) in vptr_regs:
                            vcs.append(vc2[1])
                    break
                if len(ops2) == 2 and mn2 == 'mov':
                    d, s = reg_of(ops2[0]), ops2[1]
                    sm = RE_MEM.match(s)
                    if d and sm and sm.group(2) in track and not sm.group(4):
                        vptr_regs.add(d)
                        track.discard(d)
                        continue
                    if d and reg_of(s) in track:
                        track.add(d)
                        continue
                if ops2 and mn2 not in NO_WRITE_OP0:
                    d = reg_of(ops2[0])
                    if d:
                        track.discard(d)
                        vptr_regs.discard(d)
                if mn2 in ('ret',):
                    break
            if vcs:
                acc['vc'] = vcs
            if passed:
                acc['pass'] = passed
            if ret:
                acc['ret'] = 1
            acc['after'] = after
            if idx > 0:
                p = insns[idx - 1]
                acc['before'] = p[1] + ''.join(f' /* {c} */' for c in p[2] if not c.startswith('this+'))
            accesses.append(acc)
        # Origem de parâmetros (aproximação linear em ordem de endereço).
        if mn == 'call':
            for r in VOLATILE:
                origin.pop(r, None)
            t = call_target(asm)
            src = t if t is not None else ('v:' + vc[1] if vc else None)
            if src is not None:
                origin['rax'] = ('ret', src)
                origin['xmm0'] = ('ret', src)
        elif ops and mn not in NO_WRITE_OP0:
            d = reg_of(ops[0])
            if d:
                s_ = reg_of(ops[1]) if len(ops) == 2 else None
                if mn in ('mov', 'movaps', 'movss', 'movsd') and s_ in origin and len(ops[0]) >= 3 and ops[0] in R64 and \
                        (ops[0] == d or ops[0].startswith('xmm')):
                    origin[d] = origin[s_]
                else:
                    origin.pop(d, None)
    out['acc'] = accesses
    if len(insns) <= SHORT_FN:
        out['asm'] = [asm + ''.join(f' /* {c} */' for c in com) + (f'  // vcall {vc[1]}' if vc else '')
                      for a, asm, com, vc in insns]
    return out


def scan_file(path):
    fns = []
    cur = None
    pending = {}
    with open(path, encoding='utf-8', errors='replace') as f:
        body = None
        for l in f:
            l = l.rstrip('\n')
            if body is not None:
                if l == '}':
                    cur['insns'] = parse_function(body)
                    fns.append(analyze(cur))
                    body = None
                    cur = None
                else:
                    body.append(l)
                continue
            m = RE_HDR.match(l)
            if m:
                pending = {'addr': int(m.group(1), 16), 'size': int(m.group(2), 16), 'name': m.group(3),
                           'sig': None, 'cls': None, 'kind': None, 'sret': False}
                continue
            m = RE_SIG.match(l)
            if m and pending:
                pending['sig'] = m.group(1)
                continue
            m = RE_CLS.match(l)
            if m and pending:
                pending['cls'] = m.group(1)
                pending['kind'] = m.group(2)
                pending['sret'] = 'sret' in m.group(3)
                continue
            m = RE_FN.match(l)
            if m:
                a = int(m.group(1), 16)
                if pending and pending['addr'] == a:
                    cur = pending
                else:
                    cur = {'addr': a, 'size': 0, 'name': '', 'sig': None, 'cls': None, 'kind': None, 'sret': False}
                pending = {}
                body = []
    return path, fns


POST_TARGETS = set()


def post_calls_file(path):
    """Para cada `call <getter>` direto: (caller, 3 instruções seguintes) — uso do retorno."""
    out = {}
    cur = None
    insns = []
    with open(path, encoding='utf-8', errors='replace') as f:
        for l in f:
            m = RE_FN.match(l)
            if m:
                cur = int(m.group(1), 16)
                insns = []
                continue
            if cur is None:
                continue
            if l == '}\n':
                for i, (a, asm, com) in enumerate(insns):
                    t = call_target(asm)
                    if t in POST_TARGETS and split_asm(asm)[0] == 'call':
                        w = [x[1] + ''.join(f' /* {c} */' for c in x[2] if not c.startswith('this+')) for x in insns[i + 1:i + 4]]
                        out.setdefault(t, []).append((cur, w))
                cur = None
                continue
            m = RE_INSN.match(l.rstrip('\n'))
            if m:
                rest = m.group(2)
                j = rest.find(' /* ')
                insns.append((int(m.group(1), 16), rest[:j] if j >= 0 else rest, RE_COMMENT.findall(rest)))
    return out


def _init_post(targets):
    POST_TARGETS.update(targets)


def main_post(a, files):
    scan = {}
    for p in glob.glob(os.path.join(a.out, 'scan', '*.json')):
        for f in json.load(open(p)):
            if f.get('cls') and f['n'] <= 12 and any(x.get('ret') for x in f.get('acc', [])):
                scan[f['addr']] = f
    targets = sorted(scan)
    res = {}
    with Pool(a.jobs, initializer=_init_post, initargs=(targets,)) as p:
        for part in p.imap_unordered(post_calls_file, files, chunksize=4):
            for t, v in part.items():
                res.setdefault(t, []).extend(v)
    out = {}
    for t in sorted(res):
        v = sorted(res[t])
        # Um exemplo por caller, até 6 callers.
        seen, keep = set(), []
        for c, w in v:
            if c in seen:
                continue
            seen.add(c)
            keep.append((c, w))
            if len(keep) >= 6:
                break
        out[str(t)] = keep
    with open(os.path.join(a.out, 'post_calls.json'), 'w') as f:
        json.dump(out, f, separators=(',', ':'), sort_keys=True)
    print(f'post-calls: {len(targets)} getters, {len(out)} com chamadores diretos', file=sys.stderr)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--recomp', default='src/recomp')
    ap.add_argument('--out', default='out/phase5/naming_v2')
    ap.add_argument('--jobs', type=int, default=os.cpu_count())
    ap.add_argument('--only', help='só este arquivo (teste)')
    ap.add_argument('--post-calls', action='store_true', help='só a 2ª varredura: uso do retorno dos getters')
    a = ap.parse_args()
    files = []
    for root, _, fs in os.walk(a.recomp):
        for n in fs:
            if n.endswith('.cpp') and n not in ('dispatch_table.cpp', 'oracle_overrides.cpp'):
                files.append(os.path.join(root, n))
    files.sort()
    if a.only:
        files = [a.only]
    if a.post_calls:
        return main_post(a, files)
    os.makedirs(os.path.join(a.out, 'scan'), exist_ok=True)
    idx = {}
    tot_fn = tot_acc = 0
    with Pool(a.jobs) as p:
        for path, fns in p.imap_unordered(scan_file, sorted(files, key=lambda x: -os.path.getsize(x)), chunksize=1):
            rel = os.path.relpath(path, a.recomp)
            dst = os.path.join(a.out, 'scan', rel.replace('/', '__') + '.json')
            with open(dst, 'w') as f:
                json.dump(fns, f, separators=(',', ':'), sort_keys=True)
            idx[rel] = {'functions': len(fns), 'accesses': sum(len(x.get('acc', [])) for x in fns)}
            tot_fn += len(fns)
            tot_acc += idx[rel]['accesses']
    with open(os.path.join(a.out, 'scan_index.json'), 'w') as f:
        json.dump({'files': dict(sorted(idx.items())), 'functions': tot_fn, 'accesses': tot_acc}, f, indent=1)
    print(f'{len(files)} arquivos, {tot_fn} funções, {tot_acc} acessos this+0x.. (incl. lea)', file=sys.stderr)


if __name__ == '__main__':
    main()
