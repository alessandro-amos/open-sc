#!/usr/bin/env python3
"""Passo 5.4b: nomes de variáveis locais de registrador (`rdi`, `rax`, `r15`, `xmm0`...) nas funções
`--native-sig` dos módulos principais do jogo, sugeridos por `claude-haiku-5-5` (Message Batches API,
structured outputs estritos) e gravados em `metadata/local_renames.toml`.

Subcomandos:
  extract      varre a árvore emitida e grava os dossiês (out/phase5/local_naming/dossiers.jsonl)
  build        monta as requisições Batch (1 função por requisição) + dry-run de custo
  smoke        N requisições síncronas (preço padrão) para conferir o formato
  submit       envia os lotes (aborta se o custo esperado passar de --max-cost-usd)
  fetch        espera os lotes, baixa resultados e registra o custo real (usage de cada resultado)
  consolidate  valida 100% das sugestões e grava metadata/local_renames.toml
  check        revalida mecanicamente o TOML contra os dossiês (identificador, palavra-chave, colisão)

Só `high` e `medium` viram `status = "approved"`; `low` fica `status = "proposed"` (nunca vira
identificador C++). A chave da API é lida de --key-file (padrão out/phase5/.anthropic_key) e passada só
ao cliente oficial `anthropic`; nunca é impressa nem gravada. Rodar com:
  uv run --with anthropic python3 tools/sc-migrate/scripts/name_locals.py <subcomando>
"""
import argparse
import collections
import json
import os
import re
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..', '..'))
SRC = 'out/phase5/typed_recomp/src_visual_final'
OUT = 'out/phase5/local_naming'
TOML = 'metadata/local_renames.toml'
MODEL = 'claude-haiku-5-5'
# Preço Batch (50% do padrão) do claude-haiku-5-5, USD/MTok; faixa > 100K tokens de entrada: 0,25/1,25.
PRICE_IN, PRICE_OUT, LONG_TH, PRICE_IN_LONG, PRICE_OUT_LONG = 0.05, 0.25, 100_000, 0.25, 1.25
MODULES = ('GlassBox/', 'SimCity/SCTransport/', 'SimCity/SCTerrain/', 'SimCity/SCZoning/', 'SimCity/SCUI/',
           'SimCity/SCGraphics/')
EXCLUDE_NS = ('eastl::', 'std::', '__gnu_cxx::', 'boost::')
MIN_BODY_LINES = 11  # funções triviais (≤ 10 linhas de corpo) ficam de fora
PART_MAX = 5000

RE_REG = re.compile(r'^(?:r[abcd]x|r[sd]i|rbp|r8|r9|r1[0-5]|xmm(?:[0-9]|1[0-5]))$')
RE_HDR = re.compile(r'^// 0x([0-9a-f]+) size=0x[0-9a-f]+ "(.*)"$')
RE_STATIC = re.compile(r'^static [A-Za-z0-9_]+ ([A-Za-z0-9_]+)\((.*)\) \{$')
RE_IDENT = re.compile(r'^[a-z][A-Za-z0-9]{0,39}$')  # lowerCamelCase ASCII, 1..40
CPP_KEYWORDS = set('''alignas alignof and and_eq asm auto bitand bitor bool break case catch char char8_t char16_t
char32_t class compl concept const consteval constexpr constinit const_cast continue co_await co_return co_yield
decltype default delete do double dynamic_cast else enum explicit export extern false float for friend goto if
inline int long mutable namespace new noexcept not not_eq nullptr operator or or_eq private protected public
register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch
template this thread_local throw true try typedef typeid typename union unsigned using virtual void volatile
wchar_t while xor xor_eq'''.split())
# Nomes que podem ser macros/globais da libc/runtime ou identificadores fixos do código emitido.
RESERVED = set('''ctx self pThis sp sc off sc_off main errno assert stdin stdout stderr unix linux major minor
makedev offsetof isnan isinf isfinite isnormal signbit fpclassify setjmp longjmp va_list va_start va_end va_arg
abs fabs min max memcpy memset memmove strlen printf exit abort time clock rand rindex bzero select
signal raise environ optarg optind errno_t size_t ssize_t ptrdiff_t intptr_t uintptr_t nullptr_t
uint8_t uint16_t uint32_t uint64_t int8_t int16_t int32_t int64_t flags mxcsr ea jt fn tmp'''.split())


def rp(*p):
    return os.path.join(ROOT, *p)


# ---------------------------------------------------------------------------------------------
# Tokenização (mesma regra do lado Rust: pula comentários, strings e chars; marca membro `->x`/`.x`/`::x`)

def idents(code):
    """[(ident, start, end, is_member)] dos identificadores de código (fora de comentários/literais)."""
    out = []
    i, n = 0, len(code)
    while i < n:
        c = code[i]
        if code.startswith('//', i):
            j = code.find('\n', i)
            i = n if j < 0 else j
        elif code.startswith('/*', i):
            j = code.find('*/', i + 2)
            i = n if j < 0 else j + 2
        elif c == '"' or c == "'":
            j = i + 1
            while j < n and code[j] != c:
                j += 2 if code[j] == '\\' else 1
            i = j + 1
        elif c.isdigit():
            j = i
            while j < n and (code[j].isalnum() or code[j] in '_.\''):
                j += 1
            i = j
        elif c.isalpha() or c == '_':
            j = i
            while j < n and (code[j].isalnum() or code[j] == '_'):
                j += 1
            k = i - 1
            while k >= 0 and code[k] in ' \t':
                k -= 1
            mem = k >= 0 and (code[k] == '.' or (k >= 1 and code[k - 1:k + 1] in ('->', '::')))
            out.append((code[i:j], i, j, mem))
            i = j
        else:
            i += 1
    return out


# ---------------------------------------------------------------------------------------------
# Extração

def module_of(rel):
    for m in MODULES:
        if rel.startswith(m):
            return m.rstrip('/')
    return None


RE_MANGLED_EXCL = re.compile(r'^_{1,2}Z(?:N[KVrO]*|)(?:5eastl|St|9__gnu_cxx|5boost)')


def excluded_ns(sig, sym=''):
    if RE_MANGLED_EXCL.match(sym) or RE_MANGLED_EXCL.match(sig):
        return True
    head = sig.split('(', 1)[0]
    return any(re.search(r'(^|[\s&*<,])' + re.escape(ns), head) for ns in EXCLUDE_NS)


def parse_file(path, rel):
    lines = open(path, encoding='utf-8').read().split('\n')
    i = 0
    res = []
    while i < len(lines):
        m = RE_HDR.match(lines[i])
        if not m:
            i += 1
            continue
        addr, sym = int(m.group(1), 16), m.group(2)
        j = i + 1
        hdr = [lines[i]]
        while j < len(lines) and lines[j].startswith('//'):
            hdr.append(lines[j])
            j += 1
        if j >= len(lines) or not any(h.startswith('// [5.2b] --native-sig') for h in hdr):
            i = j
            continue
        sm = RE_STATIC.match(lines[j])
        if not sm:
            i = j
            continue
        end_tag = f'extern "C" void sc_fn_{addr:x}(CpuCtx *ctx) {{'
        k = j + 1
        while k < len(lines) and lines[k] != end_tag:
            k += 1
        if k >= len(lines) or lines[k - 1] != '}':
            raise SystemExit(f'{rel}: fim da função 0x{addr:x} não encontrado')
        fn_lines = lines[j:k]  # assinatura .. '}'
        sig = next((h.split('assinatura: ', 1)[1] for h in hdr if h.startswith('// [5.1] assinatura: ')), sym)
        res.append({'addr': addr, 'sym': sym, 'sig': sig, 'fname': sm.group(1), 'hdr': hdr, 'fn': fn_lines,
                    'file': rel, 'module': module_of(rel)})
        i = k
    return res


def analyze(f):
    code = '\n'.join(f['fn'])
    toks = idents(code)
    regs = collections.Counter(t for t, _, _, mem in toks if not mem and RE_REG.match(t))
    params_line = f['fn'][0]
    pm = RE_STATIC.match(params_line)
    params = [p.strip().split()[-1].lstrip('*&') for p in pm.group(2).split(',') if p.strip()] if pm.group(2).strip() else []
    names = sorted({t for t, _, _, _ in toks})  # todos os identificadores (inclusive membros) = escopo visível
    return regs, params, names


def cmd_extract(a):
    src = rp(a.src)
    funcs = []
    stats = collections.Counter()
    for dp, dns, fns in os.walk(src):
        dns.sort()
        for fn in sorted(fns):
            if not fn.endswith('.cpp'):
                continue
            rel = os.path.relpath(os.path.join(dp, fn), src)
            if not module_of(rel):
                continue
            for f in parse_file(os.path.join(dp, fn), rel):
                stats['native'] += 1
                if excluded_ns(f['sig'], f['sym']):
                    stats['skip_template_ns'] += 1
                    continue
                body = len(f['fn']) - 2
                regs, params, names = analyze(f)
                if not regs:
                    stats['skip_no_reg_locals'] += 1
                    continue
                if body < MIN_BODY_LINES:
                    stats['skip_trivial'] += 1
                    continue
                stats['eligible'] += 1
                stats['regs'] += len(regs)
                funcs.append({'addr': f'0x{f["addr"]:x}', 'file': f['file'], 'module': f['module'], 'sig': f['sig'],
                              'fname': f['fname'], 'params': params, 'regs': dict(sorted(regs.items())),
                              'scope': names, 'text': '\n'.join(f['hdr'] + f['fn'])})
    funcs.sort(key=lambda x: int(x['addr'], 16))
    os.makedirs(rp(a.out), exist_ok=True)
    with open(rp(a.out, 'dossiers.jsonl'), 'w') as fo:
        for f in funcs:
            fo.write(json.dumps(f, ensure_ascii=False, sort_keys=True) + '\n')
    by_mod = collections.Counter(f['module'] for f in funcs)
    summ = {'src': a.src, 'stats': dict(stats), 'by_module': dict(sorted(by_mod.items()))}
    json.dump(summ, open(rp(a.out, 'extract_summary.json'), 'w'), indent=1, sort_keys=True)
    print(json.dumps(summ, indent=1, ensure_ascii=False))


# ---------------------------------------------------------------------------------------------
# Requisições

SYSTEM = """You name local variables in C++ code that was mechanically recompiled from an x86-64 binary of the game SimCity (2013, EA/Maxis; engines GlassBox, Swarm, Spark). Each function body is semantically exact; the recompiler kept the guest CPU registers as plain C++ locals or parameters named after the register (rax, rbx, rcx, rdx, rsi, rdi, rbp, r8-r15, and xmmN for SSE registers, which are references `ScXmm &xmm0`).

Context you can rely on:
- `self->field` is the object `this` (field names are real, e.g. self->mpEcoGame). `pThis` is the raw this pointer.
- `sc::vcall(ctx, obj, slot, site, obj, args...)` is a virtual call; the trailing `// Class::Method(...)` comment names the callee when known. `sc::call`/direct calls likewise carry comments.
- `sc_load32(p)`/`sc_store64(p, v)` are memory loads/stores; `sc_load32(r15)` means r15 holds a pointer.
- The `// [5.1] assinatura:` header line is the original C++ signature of the function.

Task: for each register-named local listed by the user, decide whether it has ONE dominant, consistent role across the whole function (e.g. it always holds the same object pointer, the same loop index, the same count, the return value being built). If so, propose a descriptive lowerCamelCase C++ name such as pEcoGame, unitId, slotRef, pPathNode, elapsedSec, isValid, i, count, pEntry, result.
Conventions: pointer -> `p` prefix (pUnit); boolean -> is/has (isValid); float in xmm -> plain noun (scale, deltaTime). Names must be ASCII [a-z][A-Za-z0-9]*, 2-40 chars, not a C++ keyword, not a register name, and must not equal any identifier listed under "taken".

Confidence:
- high: the register holds the same clearly identifiable value everywhere it is written (or nearly so), evidenced by field names, callee comments or the signature.
- medium: one role clearly dominates and the name is accurate for the important uses; a couple of incidental writes may differ slightly but are compatible with the name.
- low: the register is reused for unrelated values (e.g. scratch for several different things), or its meaning is a guess. Still give your best name, marked low.
Never invent meaning you cannot see in the code. Prefer `low` over a misleading name. Return one entry per listed register, in the given order."""

USER_TMPL = """Function at guest {addr} ({module}), original signature: {sig}

Register-named locals/parameters to name (register: number of uses): {regs}
Taken identifiers (do not reuse any of these as a name): {taken}

```cpp
{text}
```"""


ALL_REGS = ['rax', 'rbx', 'rcx', 'rdx', 'rsi', 'rdi', 'rbp', 'r8', 'r9', 'r10', 'r11', 'r12', 'r13', 'r14', 'r15'] + \
    [f'xmm{i}' for i in range(16)]


def schema_for(regs):
    # Schema único para todas as requisições (enum com todos os registradores): o limite de compilação de
    # gramática (50/min por organização) não admite um schema por função. O consolidador barra
    # registradores fora da função.
    regs = ALL_REGS
    return {
        'type': 'object',
        'properties': {'locals': {'type': 'array', 'items': {
            'type': 'object',
            'properties': {
                'reg': {'type': 'string', 'enum': list(regs)},
                'name': {'type': 'string'},
                'confidence': {'type': 'string', 'enum': ['high', 'medium', 'low']},
                'reason': {'type': 'string'},
            },
            'required': ['reg', 'name', 'confidence', 'reason'],
            'additionalProperties': False,
        }}},
        'required': ['locals'],
        'additionalProperties': False,
    }


def taken_for(d):
    return sorted(x for x in d['scope'] if not RE_REG.match(x) and not x.startswith('sc_') and x != 'sc')


def make_request(d, effort, max_tokens):
    regs = d['regs']
    user = USER_TMPL.format(addr=d['addr'], module=d['module'], sig=d['sig'],
                            regs=', '.join(f'{r}: {n}' for r, n in regs.items()),
                            taken=', '.join(taken_for(d)), text=d['text'])
    return {'custom_id': 'f' + d['addr'][2:], 'params': {
        'model': MODEL, 'max_tokens': max_tokens, 'system': SYSTEM,
        'messages': [{'role': 'user', 'content': user}],
        'output_config': {'effort': effort, 'format': {'type': 'json_schema', 'schema': schema_for(regs)}},
    }}


def estimate_tokens(chars):
    return int(chars / 3.2) + 40  # código C++ denso: ~3,2 chars/token


def req_cost(ti, to):
    if ti > LONG_TH:
        return (ti * PRICE_IN_LONG + to * PRICE_OUT_LONG) / 1e6
    return (ti * PRICE_IN + to * PRICE_OUT) / 1e6


def n_regs(r):
    m = re.search(r'Register-named locals/parameters to name \(register: number of uses\): (.*)', r['params']['messages'][0]['content'])
    return m.group(1).count(':') if m else 4


def estimate(reqs, think=700, per_reg=45):
    tin = tout = 0
    cost = 0.0
    for r in reqs:
        ch = len(r['params']['system']) + len(r['params']['messages'][0]['content']) + \
            len(json.dumps(r['params']['output_config']))
        ti = estimate_tokens(ch)
        to = think + per_reg * n_regs(r)
        tin += ti
        tout += to
        cost += req_cost(ti, to)
    return tin, tout, cost


def read_jsonl(p):
    return [json.loads(l) for l in open(p) if l.strip()]


def errored_ids(paths):
    out = set()
    for p in paths:
        for line in open(p):
            if line.strip():
                cid, locs, err = parse_result(line)
                if err:
                    out.add(cid)
    return out


def cmd_build(a):
    ds = read_jsonl(rp(a.out, 'dossiers.jsonl'))
    if a.retry_from:
        only = errored_ids(a.retry_from)
        ds = [d for d in ds if 'f' + d['addr'][2:] in only]
    reqs = [make_request(d, a.effort, a.max_tokens) for d in ds]
    d = rp(a.out, a.dir)
    os.makedirs(d, exist_ok=True)
    for f in os.listdir(d):
        os.remove(os.path.join(d, f))
    paths = []
    for k in range(0, len(reqs), PART_MAX):
        p = os.path.join(d, f'part{k // PART_MAX:02d}.jsonl')
        with open(p, 'w') as fo:
            for r in reqs[k:k + PART_MAX]:
                fo.write(json.dumps(r, ensure_ascii=False, sort_keys=True) + '\n')
        paths.append(p)
    tin, tout, cost = estimate(reqs)
    worst = sum(req_cost(estimate_tokens(len(r['params']['messages'][0]['content']) + len(SYSTEM)),
                         r['params']['max_tokens']) for r in reqs)
    sizes = sorted(len(r['params']['messages'][0]['content']) for r in reqs)
    print(f'{len(reqs)} requisições (1 função cada) em {len(paths)} partes; effort={a.effort} max_tokens={a.max_tokens}')
    print(f'chars por requisição: mediana {sizes[len(sizes) // 2]:,}, p95 {sizes[int(len(sizes) * .95)]:,}, máx {sizes[-1]:,}')
    print(f'dry-run: ~{tin:,} tokens in / ~{tout:,} out → US$ {cost:.2f} esperado (Batch {MODEL}); '
          f'teto com max_tokens cheio US$ {worst:.2f}')


# ---------------------------------------------------------------------------------------------
# API (SDK oficial). A chave nunca é impressa.

def client(key_file):
    import anthropic
    with open(rp(key_file)) as f:
        key = f.read().strip()
    return anthropic.Anthropic(api_key=key, max_retries=4)


def usage_cost(u):
    return req_cost(u.input_tokens, u.output_tokens)


def cmd_smoke(a):
    c = client(a.key_file)
    reqs = [r for p in sorted(os.listdir(rp(a.out, 'requests'))) if p.endswith('.jsonl') and '_' not in p
            for r in read_jsonl(rp(a.out, 'requests', p))]
    pick = [r for r in reqs if r['custom_id'] in a.ids] if a.ids else reqs[:a.n]
    tot = 0.0
    os.makedirs(rp(a.out, 'smoke'), exist_ok=True)
    for r in pick:
        m = c.messages.create(**r['params'])
        cost = usage_cost(m.usage) * 2  # síncrono = preço padrão
        tot += cost
        txt = next((b.text for b in m.content if b.type == 'text'), '')
        with open(rp(a.out, 'smoke', r['custom_id'] + '.json'), 'w') as f:
            f.write(txt)
        print(f'{r["custom_id"]}: stop={m.stop_reason} in={m.usage.input_tokens} out={m.usage.output_tokens} '
              f'custo(padrão)=US$ {cost:.4f}\n  {txt[:600]}')
    print(f'total smoke (preço padrão): US$ {tot:.4f}')
    if a.cost_json:
        prev = json.load(open(rp(a.cost_json))) if os.path.exists(rp(a.cost_json)) else {}
        prev.setdefault('smoke', {'cost': 0.0, 'requests': 0})
        prev['smoke']['cost'] += tot
        prev['smoke']['requests'] += len(pick)
        json.dump(prev, open(rp(a.cost_json), 'w'), indent=1, sort_keys=True)


def cmd_submit(a):
    from anthropic.types.message_create_params import MessageCreateParamsNonStreaming
    from anthropic.types.messages.batch_create_params import Request
    allr = [(p, read_jsonl(p)) for p in a.jsonl]
    reqs = [r for _, rs in allr for r in rs]
    tin, tout, exp = estimate(reqs)
    print(f'{len(reqs)} requisições; custo esperado US$ {exp:.2f}')
    if exp > a.max_cost_usd:
        sys.exit(f'custo esperado US$ {exp:.2f} > --max-cost-usd {a.max_cost_usd}: abortado')
    if a.dry_run:
        return
    c = client(a.key_file)
    for p, rs in allr:
        b = c.messages.batches.create(requests=[
            Request(custom_id=r['custom_id'], params=MessageCreateParamsNonStreaming(**r['params'])) for r in rs])
        meta = {'batch_id': b.id, 'jsonl': os.path.relpath(p, ROOT), 'requests': len(rs),
                'submitted_at': b.created_at.isoformat(), 'status': b.processing_status}
        json.dump(meta, open(p.replace('.jsonl', '_meta.json'), 'w'), indent=1)
        print(f'{os.path.basename(p)}: {b.id} ({len(rs)} req) {b.processing_status}', flush=True)


def cmd_fetch(a):
    c = client(a.key_file)
    metas = [json.load(open(m)) for m in a.meta]
    t0 = time.time()
    while True:
        st = [c.messages.batches.retrieve(m['batch_id']) for m in metas]
        done = all(b.processing_status == 'ended' for b in st)
        rc = collections.Counter()
        for b in st:
            for k in ('processing', 'succeeded', 'errored', 'canceled', 'expired'):
                rc[k] += getattr(b.request_counts, k)
        print(f'[{time.time() - t0:5.0f}s] ' + ' '.join(f'{k}={v}' for k, v in rc.items()), flush=True)
        if done or a.no_wait:
            break
        time.sleep(a.poll)
    if not done:
        return
    tot = {'in': 0, 'out': 0, 'cost': 0.0, 'succeeded': 0, 'errored': 0, 'other': 0, 'max_tokens': 0}
    for mp, m in zip(a.meta, metas):
        outp = mp.replace('_meta.json', '_results.jsonl')
        n = 0
        with open(outp, 'w') as f:
            for r in c.messages.batches.results(m['batch_id']):
                d = r.model_dump(mode='json')
                f.write(json.dumps(d, ensure_ascii=False, sort_keys=True) + '\n')
                n += 1
                if r.result.type == 'succeeded':
                    u = r.result.message.usage
                    tot['in'] += u.input_tokens
                    tot['out'] += u.output_tokens
                    tot['cost'] += usage_cost(u)
                    tot['succeeded'] += 1
                    tot['max_tokens'] += r.result.message.stop_reason == 'max_tokens'
                elif r.result.type == 'errored':
                    tot['errored'] += 1
                else:
                    tot['other'] += 1
        m['status'] = 'ended'
        m['results'] = os.path.relpath(outp, ROOT)
        m['results_count'] = n
        json.dump(m, open(mp, 'w'), indent=1)
    print(f'resultados: {tot["succeeded"]} ok ({tot["max_tokens"]} truncadas em max_tokens), {tot["errored"]} errored, '
          f'{tot["other"]} outros; usage real {tot["in"]:,} in / {tot["out"]:,} out → US$ {tot["cost"]:.4f} (Batch {MODEL})')
    if a.cost_json:
        prev = json.load(open(rp(a.cost_json))) if os.path.exists(rp(a.cost_json)) else {}
        prev[a.label] = {**tot, 'batches': [m['batch_id'] for m in metas]}
        json.dump(prev, open(rp(a.cost_json), 'w'), indent=1, sort_keys=True)


# ---------------------------------------------------------------------------------------------
# Validação + TOML

SUBREGS = set('eax ebx ecx edx esi edi ebp esp ax bx cx dx si di bp al ah bl bh cl ch dl dh sil dil bpl spl rsp rip'.split())


def name_problem(name, reg, d, chosen):
    """Motivo pelo qual `name` não pode substituir `reg` na função `d` (None = ok)."""
    if not RE_IDENT.match(name):
        return 'identificador inválido'
    if name in CPP_KEYWORDS:
        return 'palavra-chave'
    if name.startswith('__') or re.match(r'^_[A-Z]', name) or '__' in name:
        return 'prefixo reservado'
    # mesma regra de `looks_like_reg` em crates/sc-recomp/src/typed/local_renames.rs
    if RE_REG.match(name) or name.startswith(('xmm', 'jt_tgt_')) or name in SUBREGS or re.match(r'^r\d+[dwb]?$', name):
        return 'nome de registrador'
    if name in RESERVED or name.lower().startswith('sc') and name[2:3].isupper() or name.startswith('sc_'):
        return 'reservado (runtime/macro)'
    if name.startswith(('ScView', 'Sc')):
        return 'reservado (tipo)'
    if name in d['scope']:
        return 'colide com identificador da função'
    if name in chosen.values():
        return 'duplicado na função'
    return None


def parse_result(line):
    r = json.loads(line) if isinstance(line, str) else line
    if r['result']['type'] != 'succeeded':
        return r['custom_id'], None, r['result']['type']
    msg = r['result']['message']
    if msg.get('stop_reason') != 'end_turn':
        return r['custom_id'], None, f'stop_reason={msg.get("stop_reason")}'
    txt = next((b['text'] for b in msg['content'] if b['type'] == 'text'), '')
    try:
        return r['custom_id'], json.loads(txt)['locals'], None
    except Exception as e:  # noqa: BLE001
        return r['custom_id'], None, f'json: {e}'


def toml_str(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"').replace('\n', ' ') + '"'


def cmd_consolidate(a):
    ds = {('f' + d['addr'][2:]): d for d in read_jsonl(rp(a.out, 'dossiers.jsonl'))}
    results = {}
    errs = {}
    for p in a.results:
        for line in open(p):
            if line.strip():
                cid, locs, err = parse_result(line)
                if err:
                    errs[cid] = err.split(':')[0]
                    continue
                results[cid] = locs
    errs = collections.Counter(v for k, v in errs.items() if k not in results)  # sem resultado nem no reenvio
    st = collections.Counter()
    entries = []
    for cid in sorted(results, key=lambda c: int(c[1:], 16)):
        d = ds.get(cid)
        if d is None:
            st['sem_dossie'] += 1
            continue
        chosen = {}
        seen_reg = set()
        for e in results[cid]:
            reg, name, conf, why = e['reg'], e['name'].strip(), e['confidence'], e['reason'].strip()
            if reg not in d['regs'] or reg in seen_reg:
                st['reg_invalido_ou_repetido'] += 1
                continue
            seen_reg.add(reg)
            st[f'conf_{conf}'] += 1
            prob = name_problem(name, reg, d, chosen)
            if prob:
                st['rejeitado_' + prob] += 1
                status = 'rejected'
            elif conf in ('high', 'medium'):
                status = 'approved'
                chosen[reg] = name
            else:
                status = 'proposed'
            st['status_' + status] += 1
            entries.append({'addr': d['addr'], 'reg': reg, 'name': name, 'confidence': conf, 'status': status,
                            'function': d['sig'], 'reason': (f'[{prob}] ' if prob else '') + why})
    fn_appr = len({e['addr'] for e in entries if e['status'] == 'approved'})
    with open(rp(a.toml), 'w') as fo:
        fo.write('# Passo 5.4b: nomes de locais de registrador nas funções --native-sig (sc-recomp --local-renames).\n')
        fo.write(f'# Gerado por tools/sc-migrate/scripts/name_locals.py consolidate ({MODEL}, Batch API).\n')
        fo.write('# Só status = "approved" (confiança high/medium, validada mecanicamente) vira identificador C++;\n')
        fo.write('# "proposed" (low) e "rejected" (falhou na validação) ficam só como registro.\n')
        fo.write(f'# {sum(1 for e in entries if e["status"] == "approved")} approved em {fn_appr} funções.\n')
        for e in entries:
            fo.write('\n[[local]]\n')
            fo.write(f'addr = "{e["addr"]}"\nreg = "{e["reg"]}"\nname = {toml_str(e["name"])}\n')
            fo.write(f'confidence = "{e["confidence"]}"\nstatus = "{e["status"]}"\n')
            fo.write(f'function = {toml_str(e["function"])}\nreason = {toml_str(e["reason"])}\n')
    summ = {'funcoes_com_resultado': len(results), 'erros_resultado': dict(errs), 'stats': dict(sorted(st.items())),
            'funcoes_com_approved': fn_appr, 'toml': a.toml}
    json.dump(summ, open(rp(a.out, 'consolidate_summary.json'), 'w'), indent=1, sort_keys=True, ensure_ascii=False)
    print(json.dumps(summ, indent=1, ensure_ascii=False))


def cmd_check(a):
    import tomllib
    ds = {d['addr']: d for d in read_jsonl(rp(a.out, 'dossiers.jsonl'))}
    t = tomllib.load(open(rp(a.toml), 'rb'))
    bad = 0
    per = collections.defaultdict(dict)
    st = collections.Counter()
    for e in t.get('local', []):
        st[e['status']] += 1
        assert e['status'] in ('approved', 'proposed', 'rejected'), e
        assert e['confidence'] in ('high', 'medium', 'low'), e
        if e['status'] == 'approved' and e['confidence'] == 'low':
            print(f'ERRO: low aprovado {e["addr"]} {e["reg"]}')
            bad += 1
        if e['status'] != 'approved':
            continue
        d = ds.get(e['addr'])
        if d is None or e['reg'] not in d['regs']:
            print(f'ERRO: {e["addr"]} {e["reg"]} fora dos dossiês')
            bad += 1
            continue
        prob = name_problem(e['name'], e['reg'], d, per[e['addr']])
        if prob:
            print(f'ERRO: {e["addr"]} {e["reg"]}→{e["name"]}: {prob}')
            bad += 1
        per[e['addr']][e['reg']] = e['name']
    print(f'{sum(st.values())} entradas ({dict(st)}); {len(per)} funções com approved; {bad} erros')
    if bad:
        sys.exit(1)


# ---------------------------------------------------------------------------------------------
# Prova de renomeio alfa na árvore emitida: desfazer `nome→reg` em cada função marcada com
# `// [5.4b]` tem de reproduzir a árvore sem --local-renames byte a byte.

RE_NOTE = re.compile(r'^// \[5\.4b\] locais nomeados \(metadata/local_renames\.toml\): (.*)$')


def undo_renames(text, inv):
    o, last = [], 0
    for t, i, j, mem in idents(text):
        if not mem and t in inv:
            o.append(text[last:i])
            o.append(inv[t])
            last = j
    o.append(text[last:])
    return ''.join(o)


def cmd_verify_tree(a):
    base, gold = rp(a.base), rp(a.gold)
    st = collections.Counter()
    bad = []
    for dp, dns, fns in os.walk(gold):
        dns.sort()
        for fn in sorted(fns):
            gp = os.path.join(dp, fn)
            rel = os.path.relpath(gp, gold)
            bp = os.path.join(base, rel)
            if rel == 'tree_sha256.txt':
                continue
            st['files'] += 1
            g = open(gp, encoding='utf-8').read()
            b = open(bp, encoding='utf-8').read()
            if g == b:
                continue
            st['files_changed'] += 1
            gl, out, i = g.split('\n'), [], 0
            while i < len(gl):
                m = RE_NOTE.match(gl[i])
                if not m:
                    out.append(gl[i])
                    i += 1
                    continue
                inv = {}
                for pair in m.group(1).split(', '):
                    r, n = pair.split('→')
                    inv[n] = r
                st['functions'] += 1
                st['locals'] += len(inv)
                # a função: do próximo `static` até a `}` antes do adaptador `extern "C" void sc_fn_`
                j = i + 1
                while not gl[j].startswith('extern "C" void sc_fn_'):
                    j += 1
                chunk = '\n'.join(gl[i + 1:j])
                out.extend(undo_renames(chunk, inv).split('\n'))
                i = j
            if '\n'.join(out) != b:
                bad.append(rel)
    print(json.dumps({**st, 'mismatch': len(bad)}, indent=1))
    for x in bad[:20]:
        print('DIVERGE:', x)
    if bad:
        sys.exit(1)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--out', default=OUT)
    ap.add_argument('--key-file', default='out/phase5/.anthropic_key')
    sp = ap.add_subparsers(dest='cmd', required=True)
    x = sp.add_parser('extract')
    x.add_argument('--src', default=SRC)
    x = sp.add_parser('build')
    x.add_argument('--effort', default='medium', choices=['low', 'medium', 'high'])
    x.add_argument('--max-tokens', type=int, default=12000)
    x.add_argument('--retry-from', nargs='*', help='só as requisições com erro nestes resultados')
    x.add_argument('--dir', default='requests')
    x = sp.add_parser('smoke')
    x.add_argument('--n', type=int, default=3)
    x.add_argument('--ids', nargs='*')
    x.add_argument('--cost-json')
    x = sp.add_parser('submit')
    x.add_argument('jsonl', nargs='+')
    x.add_argument('--max-cost-usd', type=float, default=6.0)
    x.add_argument('--dry-run', action='store_true')
    x = sp.add_parser('fetch')
    x.add_argument('meta', nargs='+')
    x.add_argument('--poll', type=int, default=60)
    x.add_argument('--no-wait', action='store_true')
    x.add_argument('--cost-json')
    x.add_argument('--label', default='batch')
    x = sp.add_parser('consolidate')
    x.add_argument('results', nargs='+')
    x.add_argument('--toml', default=TOML)
    x = sp.add_parser('check')
    x.add_argument('--toml', default=TOML)
    x = sp.add_parser('verify-tree')
    x.add_argument('--base', default=OUT + '/src_baseline')
    x.add_argument('--gold', default='out/phase5/typed_recomp/src_gold')
    a = ap.parse_args()
    {'extract': cmd_extract, 'build': cmd_build, 'smoke': cmd_smoke, 'submit': cmd_submit, 'fetch': cmd_fetch,
     'consolidate': cmd_consolidate, 'check': cmd_check, 'verify-tree': cmd_verify_tree}[a.cmd](a)


if __name__ == '__main__':
    main()
