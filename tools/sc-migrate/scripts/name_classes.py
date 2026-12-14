#!/usr/bin/env python3
"""Fase 5 / naming v2 — renomeação contextual dos campos `m_0x*` em 2 passadas (Batch API).

Subcomandos (todos determinísticos, exceto os que falam com a API):
  build-p1        dossiê rico por classe → <out>/p1/requests_partNN.jsonl (+ index.json, dossiers/)
  smoke           envia N requisições de um JSONL pela Messages API (síncrona) e mede usage/custo
  submit          submete JSONLs como lotes (portão --max-cost-usd sobre o teto estimado)
  fetch           espera os lotes terminarem e baixa 100% dos resultados (+ custo real do usage)
  consolidate-p1  resultados da Passada 1 → <out>/p1/names.json (validados)
  build-p2        refinamento cruzado (bases, classes dos campos, callers) → <out>/p2/requests_*.jsonl
  consolidate     P1 + P2 → <out>/final.json + metadata/renames.toml (status approved)

A chave da API é lida de --key-file (padrão out/phase5/.anthropic_key) e passada só ao cliente
oficial `anthropic`; nunca é impressa nem gravada. Rodar com: uv run --with anthropic python3 ...
"""
import argparse
import collections
import glob
import json
import os
import re
import sqlite3
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..', '..'))
CLASSES = 'out/phase5/types_with_trace/types/classes.json'
HEADERS = 'out/phase5/types_with_trace/headers'
SYMBOLS = 'out/phase1/symbols.sqlite'
OUT = 'out/phase5/naming_v2'
MODEL = 'claude-haiku-5-5'
# Preço Batch (50% do padrão) do claude-haiku-5-5, USD/MTok; faixa > 100K tokens de entrada: 0,25/1,25.
PRICE_IN, PRICE_OUT, LONG_TH, PRICE_IN_LONG, PRICE_OUT_LONG = 0.05, 0.25, 100_000, 0.25, 1.25
EXCLUDE_NS = ('eastl::', 'std::', '__gnu_cxx::', 'boost::')
PART_MAX = 1000
CPP_KEYWORDS = set('''alignas alignof and and_eq asm auto bitand bitor bool break case catch char char8_t char16_t
char32_t class compl concept const consteval constexpr constinit const_cast continue co_await co_return co_yield
decltype default delete do double dynamic_cast else enum explicit export extern false float for friend goto if
inline int long mutable namespace new noexcept not not_eq nullptr operator or or_eq private protected public
register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch
template this thread_local throw true try typedef typeid typename union unsigned using virtual void volatile
wchar_t while xor xor_eq offsetof'''.split())
GENERIC = re.compile(r'^m[pbfn]?(Field|Data|Value|Unknown|Var|Member|Temp|Tmp|Flag|State|Pad|Int|Ptr|Obj|Buffer|Unk|'
                     r'Mem|Val|Misc|Generic|Some|Thing|Item|Entry|Object|Struct|Byte|Word|Dword|Qword|Float|Bool)'
                     r'\d*$')


def rp(*p):
    return os.path.join(ROOT, *p)


def hx(v):
    return f'-0x{-v:x}' if v < 0 else f'0x{v:x}'


def parse_off(s):
    return -int(s[3:], 16) if s.startswith('-') else int(s, 16)


# ---------------------------------------------------------------------------------------------
# Insumos

def load_classes():
    d = json.load(open(rp(CLASSES)))
    return {c['name']: c for c in d['classes']}


def nonvptr_fields(c):
    return [f for f in c['fields'] if not f['vptr']]


def target_classes(classes):
    return sorted(n for n, c in classes.items() if not n.startswith(EXCLUDE_NS) and nonvptr_fields(c))


def load_symbols():
    con = sqlite3.connect(rp(SYMBOLS))
    rows = con.execute('select addr, name, module from functions order by addr').fetchall()
    names = [r[1] or '' for r in rows]
    p = subprocess.run(['c++filt'], input='\n'.join(names) + '\n', capture_output=True, text=True, check=True)
    dem = p.stdout.split('\n')[:len(names)]
    return {r[0]: (d, r[2]) for r, d in zip(rows, dem)}


RE_HMEM = re.compile(r'^    (.+?)\b(m_0x[0-9a-f]+)(\[[^\]]*\])?;\s*// \+(0x[0-9a-f]+)( \(herdado de (.+?)\))? ?(.*)$')


def load_headers():
    """classe → {rel, short, members: {m_0xNN: {off, decl, comment, inherited}}}"""
    out = {}
    root = rp(HEADERS)
    for dp, _, fs in os.walk(root):
        for f in sorted(fs):
            p = os.path.join(dp, f)
            t = open(p).read()
            m = re.search(r'^// Classe: (.+)$', t, re.M)
            if not m:
                continue
            cls = m.group(1)
            sm = re.search(r'^struct ([A-Za-z_][A-Za-z0-9_]*) \{$', t, re.M)
            mem = {}
            for l in t.splitlines():
                mm = RE_HMEM.match(l)
                if mm:
                    decl = (mm.group(1).strip() + ' ' + mm.group(2) + (mm.group(3) or '')).strip()
                    mem[mm.group(2)] = {'off': int(mm.group(4), 16), 'decl': decl, 'comment': mm.group(7).strip(),
                                        'inherited': mm.group(6), 'vptr': (mm.group(7) or '').startswith('vptr →')}
            out[cls] = {'rel': os.path.relpath(p, root), 'short': sm.group(1) if sm else None, 'members': mem}
    return out


def load_scan(out):
    fns = {}
    for p in sorted(glob.glob(rp(out, 'scan', '*.json'))):
        for f in json.load(open(p)):
            fns[f['addr']] = f
    return fns


def load_prev_approved():
    """Renames `approved` já existentes em metadata/renames.toml (antes desta rodada)."""
    import tomllib
    p = rp(OUT, 'renames_before_v2.toml')
    if not os.path.exists(p):
        p = rp('metadata', 'renames.toml')
    d = tomllib.load(open(p, 'rb'))
    out = {}
    for r in d.get('rename', []):
        if r.get('status', 'approved') == 'approved':
            out[(r['scope'], r['from'])] = r['to']
    return out


# ---------------------------------------------------------------------------------------------
# Utilidades de assinatura

def split_params(sig):
    i = sig.find('(')
    if i < 0:
        return []
    depth = 0
    cur = ''
    out = []
    j = i + 1
    while j < len(sig):
        ch = sig[j]
        if ch in '<(':
            depth += 1
        elif ch in '>)':
            if depth == 0:
                break
            depth -= 1
        if ch == ',' and depth == 0:
            out.append(cur.strip())
            cur = ''
        else:
            cur += ch
        j += 1
    if cur.strip():
        out.append(cur.strip())
    return out


def param_type(sig, origin):
    kind, idx = origin
    ps = split_params(sig or '')
    fl = [p for p in ps if p in ('float', 'double')]
    it = [p for p in ps if p not in ('float', 'double')]
    lst = fl if kind == 'float' else it
    if idx < len(lst):
        return lst[idx], (ps.index(lst[idx]) + 1 if lst[idx] in ps else idx + 1)
    return None, idx + 1


RE_NS = re.compile(r'\b(?:[A-Za-z_][A-Za-z0-9_]*::)+([A-Za-z_~][A-Za-z0-9_]*)')


def short_sig(sig, cls=None, maxlen=110):
    if not sig:
        return '?'
    s = sig
    if cls and s.startswith(cls + '::'):
        s = s[len(cls) + 2:]
    i = s.find('(')
    if i > 0:
        head, tail = s[:i], s[i:]
        tail = RE_NS.sub(r'\1', tail)
        s = head + tail
    if len(s) > maxlen:
        s = s[:maxlen - 3] + '...'
    return s


def method_name(sig):
    """`A::B::Foo(int) const` → `Foo`."""
    if not sig:
        return ''
    i = sig.find('(')
    head = sig[:i] if i > 0 else sig
    depth = 0
    last = 0
    for k, ch in enumerate(head):
        if ch == '<':
            depth += 1
        elif ch == '>':
            depth -= 1
        elif ch == ':' and depth == 0 and k + 1 < len(head) and head[k + 1] == ':':
            last = k + 2
    return head[last:]


def vcall_sig(v):
    if v.startswith('candidatos') or v.startswith('sem candidato'):
        return None
    return v.split(' | ')[0].split(' [')[0].strip()


def vcall_short(v):
    s = vcall_sig(v)
    if s:
        return short_sig(s, maxlen=100)
    v = v.split(' [')[0]
    return 'one of: ' + RE_NS.sub(r'\1', v.replace('candidatos ', ''))[:120]


# ---------------------------------------------------------------------------------------------
# Contexto global (grafo de chamadas, acessos por classe)

class Ctx:
    def __init__(self, out=OUT, need_scan=True):
        t0 = time.time()
        self.classes = load_classes()
        self.targets = target_classes(self.classes)
        self.sym = load_symbols()
        self.headers = load_headers()
        self.prev = load_prev_approved()
        self.fns = load_scan(out) if need_scan else {}
        self.by_class = collections.defaultdict(list)
        for f in self.fns.values():
            if f['cls']:
                self.by_class[f['cls']].append(f)
        self.callers = collections.defaultdict(collections.Counter)
        self.vcallers = collections.defaultdict(collections.Counter)
        for f in self.fns.values():
            for t in f['calls']:
                self.callers[t][f['addr']] += 1
            for v in f['vcalls']:
                s = vcall_sig(v)
                if s:
                    self.vcallers[s][f['addr']] += 1
        print(f'contexto: {len(self.classes)} classes, {len(self.targets)} alvo, {len(self.fns)} funções, '
              f'{len(self.headers)} headers de classe ({time.time() - t0:.1f}s)', file=sys.stderr)

    def fname(self, a, maxlen=100):
        f = self.fns.get(a)
        if f and f['sig']:
            return short_sig(f['sig'], maxlen=maxlen)
        s = self.sym.get(a)
        if s and s[0]:
            return short_sig(s[0], maxlen=maxlen)
        return f'sub_{a:x}'

    def fsig(self, a):
        f = self.fns.get(a)
        if f and f['sig']:
            return f['sig']
        s = self.sym.get(a)
        return s[0] if s else None

    def fcls(self, a):
        f = self.fns.get(a)
        return f['cls'] if f else None

    def asm_named(self, asm):
        def rep(m):
            t = int(m.group(2), 16)
            if t not in self.sym and t not in self.fns:
                return m.group(0)
            return f'{m.group(1)} <{self.fname(t, 80)}>'
        return re.sub(r'^(call|jmp) (0x[0-9a-f]+)$', rep, asm)

    def bases_chain(self, name, bo=0, seen=None):
        """[(base, offset)] transitivo pelas bases provadas."""
        seen = seen or set()
        out = []
        c = self.classes.get(name)
        if not c:
            return out
        for b in c['bases']:
            if b['name'] in seen:
                continue
            seen.add(b['name'])
            o = bo + parse_off(b['offset'])
            out.append((b['name'], o))
            out += self.bases_chain(b['name'], o, seen)
        return out

    def class_methods(self, name):
        """Endereços de métodos da classe (classes.json + banners do levantado)."""
        c = self.classes[name]
        ms = {}
        for m in c['methods']:
            a = int(m[0], 16)
            ms.setdefault(a, m[1])
        for f in self.by_class.get(name, []):
            ms.setdefault(f['addr'], f['sig'] or self.fsig(f['addr']))
        return ms

    def ext_callers(self, name, ms):
        """método → Counter(caller) de chamadores fora da classe (diretos + vcalls resolvidas)."""
        res = {}
        for a, sig in ms.items():
            cnt = collections.Counter()
            for c, n in self.callers.get(a, {}).items():
                if c in ms or self.fcls(c) == name or (self.fsig(c) or '').startswith(name + '::'):
                    continue
                cnt[c] += n
            if sig:
                for c, n in self.vcallers.get(sig, {}).items():
                    if c in ms or self.fcls(c) == name or (self.fsig(c) or '').startswith(name + '::'):
                        continue
                    cnt[c] += n
            if cnt:
                res[a] = cnt
        return res


# ---------------------------------------------------------------------------------------------
# Dossiê

def field_header_line(ctx, cname, f, hdr):
    off = parse_off(f['offset'])
    key = f'm_{hx(off)}' if off >= 0 else None
    h = hdr['members'].get(key) if hdr and key else None
    parts = [f'+{hx(off)}']
    if h:
        parts.append(f'decl `{h["decl"]}`')
    parts.append(f'raw={f["raw"]}/{f["width"]}B reads={f["reads"]} writes={f["writes"]}')
    if f['indexed']:
        parts.append(f'indexed={f["indexed"]}')
    if f['derefs']:
        parts.append(f'derefs={f["derefs"]}')
    if f['type']:
        kinds = collections.Counter()
        for e in f['type_evidence']:
            for k, n in e['kinds'].items():
                kinds[k] += n
        parts.append(f'PROVEN TYPE {f["type"]} ({", ".join(f"{k}x{n}" for k, n in kinds.most_common(4))})')
    others = [e['type'] for e in f['type_evidence'] if e['type'] != f['type']][:2]
    if others:
        parts.append('also seen as ' + ', '.join(others))
    if f['vcandidates']:
        parts.append(f'pointee vtable candidates: {", ".join(f["vcandidates"][:3])}'
                     f'{" (+%d)" % (f["vcand_count"] - 3) if f["vcand_count"] > 3 else ""}')
    if f['vslots']:
        parts.append(f'vslots called on pointee: {f["vslots"][:8]}')
    line = ' | '.join(parts)
    if h and h['comment'] and 'objeto embutido' in h['comment']:
        line += f'\n  header note: {h["comment"][:220]}'
    return line


def field_usage(ctx, cname, off, accs, sigs, budget=1600):
    """Texto de uso de um campo a partir dos acessos (lista de (fn, acc))."""
    lines = []
    by_kind = collections.OrderedDict((('W', []), ('RW', []), ('R', []), ('X', []), ('A', [])))
    facts = []
    seen_fact = set()

    def fact(s):
        if s not in seen_fact:
            seen_fact.add(s)
            facts.append(s)
    for fn, a in accs:
        m = short_sig(fn['sig'] or ctx.fsig(fn['addr']), cname, 70)
        item = f'{m} `{a["asm"]}`'
        if a.get('lock'):
            item += ' (atomic)'
        by_kind.setdefault(a['k'], []).append(item)
        if a.get('ret'):
            fact(f'RETURNED by {m}')
        p = a.get('param')
        if p:
            if p[0] == 'ret':
                src = p[1]
                src = ('virtual ' + vcall_short(src[2:])) if isinstance(src, str) else ctx.fname(src, 90)
                fact(f'assigned from return value of {src} (in {m})')
            else:
                t, pos = param_type(fn['sig'] or '', p)
                fact(f'stores parameter #{pos}{" (" + t + ")" if t else ""} of {m}')
        for v in a.get('vc', []):
            fact(f'virtual call on it: {vcall_short(v)}')
        for pos, t in a.get('pass', []):
            tgt = ('virtual ' + vcall_short(t[2:])) if isinstance(t, str) else ctx.fname(t, 90)
            what = 'address' if a['k'] == 'A' else 'value'
            role = 'as this' if pos == 0 else f'as arg{pos}'
            fact(f'{what} passed {role} to {tgt}')
        if a.get('imm') is not None and a['k'] in ('W', 'RW'):
            fact(f'written constant {a["imm"]} in {m}')
        elif a.get('imm') is not None and a['k'] == 'R':
            fact(f'compared/tested with {a["imm"]} in {m}')
    label = {'W': 'written', 'RW': 'read-modify-write', 'R': 'read', 'X': 'called through (function pointer)',
             'A': 'address taken (lea)'}
    for k, items in by_kind.items():
        if not items:
            continue
        uniq = list(dict.fromkeys(items))
        shown = uniq[:5]
        more = f' (+{len(uniq) - 5} more)' if len(uniq) > 5 else ''
        lines.append(f'  {label[k]}: ' + '; '.join(shown) + more)
    for s in facts[:10]:
        lines.append(f'  * {s}')
    # Janelas de contexto (até 2), preferindo acessos com pouca evidência direta.
    ctxs = []
    for fn, a in accs:
        if len(ctxs) >= 2:
            break
        m = short_sig(fn['sig'] or ctx.fsig(fn['addr']), cname, 50)
        w = ([ctx.asm_named(a['before'])] if a.get('before') else []) + [f'>> {a["asm"]}'] + \
            [ctx.asm_named(x) for x in a.get('after', [])]
        s = f'  ctx {m}: ' + ' ; '.join(w)
        if s not in ctxs:
            ctxs.append(s)
    lines += ctxs
    t = '\n'.join(lines)
    if len(t) > budget:
        t = t[:budget] + ' ...'
    return t


def class_context(ctx, cname, ms, callers, max_methods=40):
    c = ctx.classes[cname]
    L = []
    hdr = ctx.headers.get(cname)
    sz = c['sizeof']['value'] if c.get('sizeof') else None
    src = os.path.basename(c['source']) if c.get('source') else None
    L.append(f'CLASS {cname}')
    L.append(f'module: {c["module"]}' + (f' | source file: {src}' if src else '') + (f' | sizeof {sz}' if sz else '') +
             (' | has header' if hdr else ''))
    bases = ctx.bases_chain(cname)
    if bases:
        L.append('proven bases: ' + ', '.join(f'{b} @+{hx(o)}' for b, o in bases))
    if c.get('estimated_base'):
        L.append(f'estimated base (vtable prefix): {c["estimated_base"]["name"]}')
    vt_names = []
    for vt in c['vtables']:
        for s in vt['slots']:
            if s[1] == 'func' and len(s) > 3:
                vt_names.append(short_sig(s[3], cname, 80))
    if vt_names:
        vt_u = list(dict.fromkeys(vt_names))
        L.append(f'virtual methods ({len(vt_u)}): ' + '; '.join(vt_u[:45]) + (' ...' if len(vt_u) > 45 else ''))
    # Métodos: os que acessam campos primeiro, depois ctor/dtor, depois os demais.
    acc_cnt = {}
    for f in ctx.by_class.get(cname, []):
        offs = sorted({a['off'] for a in f.get('acc', []) if a['off'] >= 0})
        acc_cnt[f['addr']] = (offs, f['n'])
    items = []
    for a, sig in ms.items():
        offs, n = acc_cnt.get(a, ([], (ctx.fns.get(a) or {}).get('n', 0)))
        ext = sum(callers.get(a, {}).values())
        items.append((-(len(offs) > 0), -ext, a, sig, offs, n))
    items.sort()
    shown = set()
    L.append(f'methods ({len(ms)}; showing up to {max_methods}; [n insns] fields touched):')
    for _, _, a, sig, offs, n in items:
        s = short_sig(sig, cname, 90)
        if s in shown:
            continue
        shown.add(s)
        if len(shown) > max_methods:
            break
        L.append(f'  - {s} [{n}]' + (f' touches {", ".join("+" + hx(o) for o in offs[:12])}' if offs else ''))
    # Callers externos
    tot = collections.Counter()
    for a, cnt in callers.items():
        tot.update(cnt)
    if callers:
        L.append(f'external callers of this class\'s methods ({len(tot)} distinct callers):')
        ranked = sorted(callers.items(), key=lambda kv: (-sum(kv[1].values()), kv[0]))[:14]
        for a, cnt in ranked:
            cs = ', '.join(f'{ctx.fname(c, 70)}' + (f' x{n}' if n > 1 else '') for c, n in cnt.most_common(4))
            more = f' (+{len(cnt) - 4})' if len(cnt) > 4 else ''
            L.append(f'  - {short_sig(ms[a], cname, 70)} <- {cs}{more}')
    return '\n'.join(L)


def short_methods_asm(ctx, cname, budget=5000, maxn=16):
    out = []
    fs = sorted((f for f in ctx.by_class.get(cname, []) if f.get('asm') and f['n'] <= maxn and f.get('acc')),
                key=lambda f: (f['n'], f['addr']))
    used = 0
    seen = set()
    for f in fs:
        s = short_sig(f['sig'], cname, 90)
        body = [ctx.asm_named(x) for x in f['asm']]
        key = (s, tuple(body))
        if key in seen:
            continue
        seen.add(key)
        t = f'  {s}:\n' + '\n'.join('    ' + x for x in body)
        if used + len(t) > budget:
            break
        used += len(t)
        out.append(t)
    return out


SYSTEM_P1 = """You name the data members of C++ classes reverse-engineered from SimCity (2013; Maxis/EA): the GlassBox simulation engine (GB::), SimCity game code (SC::/cSC*), the Spark framework (SP::), EA Core libraries (EA::, UTF, Swarm effects, RenderWare rw::), the EAWebKit-based UI and Audiokinetic Wwise (AK, CAk*). Every member is currently called m_0xNN (NN = byte offset in the object).

You receive a dossier of hard evidence extracted mechanically from the lifted x86-64 code: proven C++ types, which methods read/write each field, constants written or compared, values stored from parameters or call returns, virtual calls made through pointer fields, values/addresses passed to calls, who calls the class's methods, and full asm of short methods. In the asm, `this` is rdi on entry (rsi for sret methods); integer args are rsi, rdx, rcx, r8, r9; float args xmm0-7; return in rax/eax/al or xmm0. `>>` marks the access being described.

Name EVERY field listed under FIELDS TO NAME exactly once, copying its offset string verbatim (e.g. "0x60").

Naming convention (EA/Maxis Hungarian style):
- mp + Noun: pointers (raw T*, AutoRefCount/intrusive/smart pointers, interface pointers): mpEcoGame, mpOwner, mpNextNode.
- mb + Predicate: booleans and 1-byte 0/1 flags: mbIsRunning, mbVisible, mbNeedsRebuild.
- mf + Noun: float/double: mfElapsedSeconds, mfMinHeight, mfScale.
- mn + Noun: integers (counts, ids, indices, enums, bit masks, hashes, handles that are integers): mnUnitCount, mnTypeId, mnSlotIndex, mnFlags.
- m + Noun: embedded structs/objects, containers (vector/map/list), strings, matrices, transforms, arrays: mTransform, mUnits, mName, mBounds.
- After the prefix use UpperCamelCase; ASCII letters and digits only; no underscores; at most 32 characters; valid C++ identifier, not a keyword.
- Names must be unique within the class and must not equal a method name of the class.

Derive each name from the evidence: the getter/setter/predicate that returns or stores it (GetFoo/SetFoo/IsFoo -> Foo), the constructor or method parameter stored in it, the virtual methods called on it, the pointee/embedded type, the constants written/compared (0/1 -> bool; -1 -> invalid id/index sentinel; masks -> flags), FNV-hashed strings, callers and the class's role. Disambiguate pairs (mStartPos/mEndPos, mfMinHeight/mfMaxHeight, mpPrevNode/mpNextNode).
FORBIDDEN lazy names: mField*, mData, mValue, mUnknown*, mVar*, mMember*, mTemp*, mFlag, mState, mPad*, mInt*, mPtr, mObj, mBuffer, or anything containing the offset. When evidence is thin, still give the most plausible specific role-based name from type + usage + class role (e.g. mnPendingRequestCount) and mark it "low".
confidence: "high" = directly supported (accessor name, stored ctor/method parameter with a meaningful type, unique virtual call target, FNV string); "medium" = strongly inferred from usage; "low" = plausible guess.
reason: at most 20 words citing the decisive evidence."""

SCHEMA = {
    'type': 'object',
    'properties': {
        'fields': {
            'type': 'array',
            'items': {
                'type': 'object',
                'properties': {
                    'offset': {'type': 'string'},
                    'name': {'type': 'string'},
                    'confidence': {'type': 'string', 'enum': ['high', 'medium', 'low']},
                    'reason': {'type': 'string'},
                },
                'required': ['offset', 'name', 'confidence', 'reason'],
                'additionalProperties': False,
            },
        }
    },
    'required': ['fields'],
    'additionalProperties': False,
}


def make_request(cid, system, user, max_tokens, effort):
    return {'custom_id': cid, 'params': {
        'model': MODEL, 'max_tokens': max_tokens, 'system': system,
        'messages': [{'role': 'user', 'content': user}],
        'output_config': {'effort': effort, 'format': {'type': 'json_schema', 'schema': SCHEMA}},
    }}


def field_accesses(ctx, cname):
    acc = collections.defaultdict(list)
    for f in sorted(ctx.by_class.get(cname, []), key=lambda f: (f['n'], f['addr'])):
        for a in f.get('acc', []):
            acc[a['off']].append((f, a))
    # Prioriza acessos informativos (retorno, parâmetro, vcall, imediato) antes dos demais.
    for k in acc:
        acc[k].sort(key=lambda fa: (-(bool(fa[1].get('ret')) * 4 + bool(fa[1].get('param')) * 3 +
                                      bool(fa[1].get('vc')) * 3 + bool(fa[1].get('pass')) * 2 +
                                      (fa[1].get('imm') is not None)), fa[0]['n'], fa[1]['a']))
    return acc


def dossier_chunks(ctx, cname, chunk_fields=50, chunk_chars=90_000):
    """→ (contexto da classe, [lista de (fields, texto)]) — campos não-vptr em ordem de offset."""
    c = ctx.classes[cname]
    hdr = ctx.headers.get(cname)
    ms = ctx.class_methods(cname)
    callers = ctx.ext_callers(cname, ms)
    head = class_context(ctx, cname, ms, callers)
    sm = short_methods_asm(ctx, cname)
    acc = field_accesses(ctx, cname)
    fields = sorted(nonvptr_fields(c), key=lambda f: parse_off(f['offset']))
    # Membros herdados do header (nomeados no dossiê da base).
    inh = []
    if hdr:
        for k, h in sorted(hdr['members'].items(), key=lambda kv: kv[1]['off']):
            if h['inherited'] and not h['vptr']:
                inh.append(f'+{hx(h["off"])} from {h["inherited"]}')
    hints = []
    for f in fields:
        k = f'm_{f["offset"]}'
        if (cname, k) in ctx.prev:
            hints.append(f'+{f["offset"]} -> {ctx.prev[(cname, k)]}')
    blocks = []
    for f in fields:
        off = parse_off(f['offset'])
        t = field_header_line(ctx, cname, f, hdr)
        u = field_usage(ctx, cname, off, acc.get(off, []), ms)
        if not u:
            u = '  (no this-relative access in the lifted methods; infer from type, neighbours and class role)'
        blocks.append((f, t + '\n' + u))
    chunks = []
    cur, cur_len = [], 0
    for f, b in blocks:
        if cur and (len(cur) >= chunk_fields or cur_len + len(b) > chunk_chars):
            chunks.append(cur)
            cur, cur_len = [], 0
        cur.append((f, b))
        cur_len += len(b) + 1
    if cur:
        chunks.append(cur)
    parts = [head]
    if inh:
        parts.append('inherited members (named in the base class dossier, do NOT name here): ' + ', '.join(inh[:40]))
    if hints:
        parts.append('earlier consensus names (Haiku 4.5 votes; reuse only if the evidence agrees): ' + ', '.join(hints))
    if sm:
        parts.append('short methods (full asm):\n' + '\n'.join(sm))
    context = '\n'.join(parts)
    return context, chunks, fields


def build_user(context, chunk, all_fields, chunk_i, n_chunks):
    L = [context, '']
    if n_chunks > 1:
        offs = ', '.join(f'+{f["offset"]}' for f in all_fields)
        L.append(f'(This class has {len(all_fields)} fields to name, split into {n_chunks} requests; this is part '
                 f'{chunk_i + 1}. All field offsets: {offs})')
    L.append(f'FIELDS TO NAME ({len(chunk)}):')
    for f, b in chunk:
        L.append(b)
    L.append('')
    L.append('Return JSON {"fields":[{"offset","name","confidence","reason"}]} with exactly these offsets: ' +
             ', '.join(f['offset'] for f, _ in chunk))
    return '\n'.join(L)


def estimate_tokens(chars):
    # Tokenizer novo (Haiku 5.5): ~3,0 chars/token em texto asm/C++, ×1,35 conservador → chars/2,2.
    return int(chars / 2.2) + 20


def write_parts(reqs, d, prefix):
    os.makedirs(d, exist_ok=True)
    for p in glob.glob(os.path.join(d, prefix + '_part*.jsonl')):
        os.remove(p)
    paths = []
    for i in range(0, len(reqs), PART_MAX):
        p = os.path.join(d, f'{prefix}_part{i // PART_MAX + 1:02d}.jsonl')
        with open(p, 'w') as f:
            for r in reqs[i:i + PART_MAX]:
                f.write(json.dumps(r, ensure_ascii=False, sort_keys=True) + '\n')
        paths.append(p)
    return paths


def estimate(reqs, out_per_field=55, think=1500):
    tin = tout = 0
    cost = 0.0
    for r in reqs:
        ch = len(r['params']['system']) + sum(len(m['content']) for m in r['params']['messages'])
        ti = estimate_tokens(ch)
        nf = r['params']['messages'][0]['content'].count('\n+0x') + 1
        to = think + out_per_field * nf
        tin += ti
        tout += to
        cost += req_cost(ti, to)
    return tin, tout, cost


def req_cost(ti, to):
    if ti > LONG_TH:
        return (ti * PRICE_IN_LONG + to * PRICE_OUT_LONG) / 1e6
    return (ti * PRICE_IN + to * PRICE_OUT) / 1e6


def cmd_build_p1(a):
    ctx = Ctx(a.out)
    reqs = []
    index = {}
    ddir = rp(a.out, 'p1', 'dossiers')
    os.makedirs(ddir, exist_ok=True)
    for ci, cname in enumerate(ctx.targets):
        context, chunks, fields = dossier_chunks(ctx, cname)
        for k, ch in enumerate(chunks):
            cid = f'p1-{ci:04d}-{k}'
            user = build_user(context, ch, fields, k, len(chunks))
            mt = min(64000, 6000 + 160 * len(ch))
            reqs.append(make_request(cid, SYSTEM_P1, user, mt, a.effort))
            index[cid] = {'class': cname, 'offsets': [f['offset'] for f, _ in ch]}
            if k == 0:
                with open(os.path.join(ddir, f'{ci:04d}.txt'), 'w') as f:
                    f.write(user)
    paths = write_parts(reqs, rp(a.out, 'p1'), 'requests')
    json.dump(index, open(rp(a.out, 'p1', 'index.json'), 'w'), indent=0, sort_keys=True)
    tin, tout, cost = estimate(reqs)
    nf = sum(len(v['offsets']) for v in index.values())
    print(f'P1: {len(ctx.targets)} classes, {nf} campos, {len(reqs)} requisições em {len(paths)} partes; '
          f'estimativa {tin:,} tokens in / {tout:,} out → US$ {cost:.2f} (Batch, {MODEL})')
    sizes = sorted(len(r['params']['messages'][0]['content']) for r in reqs)
    print(f'chars por requisição: mediana {sizes[len(sizes) // 2]:,}, p95 {sizes[int(len(sizes) * .95)]:,}, máx {sizes[-1]:,}')


# ---------------------------------------------------------------------------------------------
# API (SDK oficial). A chave nunca é impressa.

def client(key_file):
    import anthropic
    with open(rp(key_file)) as f:
        key = f.read().strip()
    return anthropic.Anthropic(api_key=key, max_retries=4)


def read_jsonl(p):
    return [json.loads(l) for l in open(p) if l.strip()]


def usage_cost(u):
    return req_cost(u.input_tokens, u.output_tokens)


def cmd_smoke(a):
    c = client(a.key_file)
    reqs = read_jsonl(a.jsonl)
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
        try:
            n = len(json.loads(txt)['fields'])
        except Exception:
            n = -1
        print(f'{r["custom_id"]}: stop={m.stop_reason} in={m.usage.input_tokens} out={m.usage.output_tokens} '
              f'campos={n} custo(padrão)=US$ {cost:.4f}')
    print(f'total smoke (preço padrão): US$ {tot:.4f}')


def cmd_submit(a):
    from anthropic.types.message_create_params import MessageCreateParamsNonStreaming
    from anthropic.types.messages.batch_create_params import Request
    allr = [(p, read_jsonl(p)) for p in a.jsonl]
    worst = 0.0
    for p, reqs in allr:
        for r in reqs:
            ch = len(r['params']['system']) + sum(len(m['content']) for m in r['params']['messages'])
            worst += req_cost(estimate_tokens(ch), r['params']['max_tokens'])
    tin, tout, exp = estimate([r for _, rs in allr for r in rs])
    print(f'{sum(len(r) for _, r in allr)} requisições; custo esperado US$ {exp:.2f}; teto (max_tokens cheio) US$ {worst:.2f}')
    if exp > a.max_cost_usd:
        sys.exit(f'custo esperado US$ {exp:.2f} > --max-cost-usd {a.max_cost_usd}: abortado')
    if a.dry_run:
        return
    c = client(a.key_file)
    metas = []
    for p, reqs in allr:
        b = c.messages.batches.create(requests=[
            Request(custom_id=r['custom_id'], params=MessageCreateParamsNonStreaming(**r['params'])) for r in reqs])
        meta = {'batch_id': b.id, 'jsonl': os.path.relpath(p, ROOT), 'requests': len(reqs),
                'submitted_at': b.created_at.isoformat(), 'status': b.processing_status}
        mp = p.replace('.jsonl', '_meta.json')
        json.dump(meta, open(mp, 'w'), indent=1)
        metas.append(mp)
        print(f'{os.path.basename(p)}: {b.id} ({len(reqs)} req) {b.processing_status}')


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
    tot = {'in': 0, 'out': 0, 'cost': 0.0, 'succeeded': 0, 'errored': 0, 'other': 0}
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
                elif r.result.type == 'errored':
                    tot['errored'] += 1
                else:
                    tot['other'] += 1
        m['status'] = 'ended'
        m['results'] = os.path.relpath(outp, ROOT)
        m['results_count'] = n
        json.dump(m, open(mp, 'w'), indent=1)
    print(f'resultados: {tot["succeeded"]} ok, {tot["errored"]} errored, {tot["other"]} outros; '
          f'usage real {tot["in"]:,} in / {tot["out"]:,} out → US$ {tot["cost"]:.4f} (Batch {MODEL})')
    if a.cost_json:
        prev = json.load(open(a.cost_json)) if os.path.exists(a.cost_json) else {}
        prev[a.label] = {**tot, 'batches': [m['batch_id'] for m in metas]}
        json.dump(prev, open(a.cost_json, 'w'), indent=1, sort_keys=True)


# ---------------------------------------------------------------------------------------------
# Validação de nomes

RE_IDENT = re.compile(r'^m[A-Za-z0-9]{1,40}$')


def name_ok(n):
    return bool(RE_IDENT.match(n)) and n not in CPP_KEYWORDS and '__' not in n


def parse_results(paths, index):
    """→ {class: {offset: {name, confidence, reason, cid}}}, stats"""
    out = collections.defaultdict(dict)
    st = collections.Counter()
    for p in paths:
        for l in open(p):
            if not l.strip():
                continue
            r = json.loads(l)
            cid = r['custom_id']
            ent = index.get(cid)
            if not ent:
                st['unknown_id'] += 1
                continue
            if r['result']['type'] != 'succeeded':
                st['not_succeeded'] += 1
                continue
            msg = r['result']['message']
            if msg.get('stop_reason') not in ('end_turn', 'stop_sequence'):
                st['stop_' + str(msg.get('stop_reason'))] += 1
            txt = next((b['text'] for b in msg['content'] if b['type'] == 'text'), '')
            try:
                fields = json.loads(txt)['fields']
            except Exception:
                st['bad_json'] += 1
                continue
            want = set(ent['offsets'])
            for f in fields:
                try:
                    off = hx(parse_off(f['offset'].strip().lower().replace('+', '')))
                except Exception:
                    st['bad_offset'] += 1
                    continue
                if off not in want:
                    st['offset_not_requested'] += 1
                    continue
                if off in out[ent['class']]:
                    st['dup_offset'] += 1
                    continue
                out[ent['class']][off] = {'name': f['name'].strip(), 'confidence': f['confidence'],
                                          'reason': f['reason'].strip(), 'cid': cid}
                st['named'] += 1
            st['missing'] += len(want - set(out[ent['class']]))
    return out, st


def is_generic(n):
    return bool(GENERIC.match(n))


def prefix_ok(name, f, hdecl=None):
    """Convenção mp/mb/mf/mn/m conforme a forma do campo (só checagens seguras)."""
    w, raw, t = f['width'], f['raw'], f['type'] or ''
    if name.startswith('mp'):
        return w == 8 or t.endswith('*') or 'AutoRefCount' in t or 'intrusive_ptr' in t or (hdecl or '').endswith('*') or \
            w == 0
    if name.startswith('mf'):
        return raw in ('float', 'double') or t in ('float', 'double') or w in (4, 8, 0)
    if name.startswith('mb'):
        return w in (1, 4, 0)
    return True


def sanitize(n):
    n = re.sub(r'[^A-Za-z0-9]', '', n)
    if not n.startswith('m'):
        n = 'm' + n[:1].upper() + n[1:]
    return n[:40]


def finalize_class(ctx, cname, names, extra_taken=()):
    """Valida e desambigua os nomes de UMA classe: identificador, palavra-chave, genérico (só
    marcado), colisão com métodos, duplicatas (sufixo com o offset). → {off: entry}"""
    c = ctx.classes[cname]
    meths = {method_name(s) for s in ctx.class_methods(cname).values() if s}
    taken = set(extra_taken)
    out = {}
    for f in sorted(nonvptr_fields(c), key=lambda f: parse_off(f['offset'])):
        off = f['offset']
        e = names.get(off)
        if not e:
            continue
        n = sanitize(e['name'])
        e = dict(e)
        e['orig'] = e['name']
        if not name_ok(n):
            continue
        if n in meths:
            n = n + 'Field'
            e['fix'] = 'colide com método'
        if n in taken:
            base = n
            n = f'{base}{off[2:].upper()}' if len(base) < 34 else f'{base[:33]}{off[2:].upper()}'
            e['fix'] = f'duplicata de {base}'
            k = 2
            while n in taken:
                n = f'{base}{off[2:].upper()}x{k}'
                k += 1
        e['name'] = n
        taken.add(n)
        out[off] = e
    return out


def cmd_consolidate_p1(a):
    ctx = Ctx(a.out, need_scan=False)
    index = json.load(open(rp(a.out, 'p1', 'index.json')))
    paths = sorted(glob.glob(rp(a.out, 'p1', 'requests_part*_results.jsonl')))
    raw, st = parse_results(paths, index)
    res = {}
    for cname in ctx.targets:
        if cname in raw:
            res[cname] = finalize_class(ctx, cname, raw[cname])
    n = sum(len(v) for v in res.values())
    conf = collections.Counter(e['confidence'] for v in res.values() for e in v.values())
    gen = sum(1 for v in res.values() for e in v.values() if is_generic(e['name']))
    json.dump(res, open(rp(a.out, 'p1', 'names.json'), 'w'), indent=1, sort_keys=True)
    print(f'P1 consolidada: {len(res)} classes, {n} campos nomeados; confiança {dict(conf)}; genéricos {gen}; {dict(st)}')


# ---------------------------------------------------------------------------------------------
# Passada 2

SYSTEM_P2 = SYSTEM_P1 + """

This is PASS 2 (critical reviewer / refiner). A first pass already proposed a name for every field. You now also see the pass-1 names of related classes: proven base classes (fields at the same offsets inside a base subobject are inherited and must reuse the base's name), the classes this class points to or embeds, and the classes whose code calls this class's methods (and what they do with the results).
For EVERY field under FIELDS TO REVIEW return the final name:
- KEEP the pass-1 name when it is specific, follows the mp/mb/mf/mn/m convention for the field's shape, and matches the evidence.
- REFINE it when it is generic (mValue, mData, mFlag, mState, mUnknown, mField, mTemp, mCount without noun, ...), uses the wrong prefix for the field's shape, contradicts accessor/caller/vcall evidence, duplicates or nearly duplicates another field, or is inconsistent with the base class / related classes.
- DISAMBIGUATE look-alike pairs within the class (mStartPos vs mEndPos, mfMinHeight vs mfMaxHeight, mpPrevNode vs mpNextNode, mnWidth vs mnHeight).
confidence must reflect the final evidence; reason (<= 20 words) says why you kept or changed it."""


def related_tables(ctx, cname, p1, maxrel=8):
    """Classes relacionadas e seus nomes P1: bases, tipos dos campos, classes chamadoras."""
    L = []
    for b, bo in ctx.bases_chain(cname)[:4]:
        if b in p1:
            items = sorted(p1[b].items(), key=lambda kv: parse_off(kv[0]))
            L.append(f'base {b} @+{hx(bo)} (pass-1 names; offsets relative to base, +{hx(bo)} here): ' +
                     ', '.join(f'+{o} {e["name"]}' for o, e in items[:60]))
    c = ctx.classes[cname]
    rel = []
    for f in c['fields']:
        t = (f['type'] or '').rstrip('*').strip()
        for cand in [t] + list(f['vcandidates'][:1]):
            if cand and cand in p1 and cand != cname and cand not in rel:
                rel.append(cand)
    for r in rel[:maxrel]:
        items = sorted(p1[r].items(), key=lambda kv: parse_off(kv[0]))
        L.append(f'field type {r} (pass-1 names): ' + ', '.join(f'+{o} {e["name"]}' for o, e in items[:30]))
    # Classes chamadoras (top 4 por número de chamadas aos métodos desta classe).
    ms = ctx.class_methods(cname)
    callers = ctx.ext_callers(cname, ms)
    ccount = collections.Counter()
    for a, cnt in callers.items():
        for cl, n in cnt.items():
            k = ctx.fcls(cl)
            if k and k != cname and k in p1:
                ccount[k] += n
    for k, _ in ccount.most_common(3):
        items = sorted(p1[k].items(), key=lambda kv: parse_off(kv[0]))
        L.append(f'caller class {k} (pass-1 names): ' + ', '.join(f'+{o} {e["name"]}' for o, e in items[:25]))
    return L


def getter_usage(ctx, cname, post):
    """Como os chamadores usam o retorno dos getters (janela pós-call coletada na 2ª varredura)."""
    L = []
    for f in ctx.by_class.get(cname, []):
        rets = sorted({a['off'] for a in f.get('acc', []) if a.get('ret')})
        if not rets or f['n'] > 12:
            continue
        uses = post.get(str(f['addr']), [])
        if not uses:
            continue
        s = short_sig(f['sig'], cname, 60)
        u = ' || '.join(f'{ctx.fname(c, 50)}: ' + ' ; '.join(ctx.asm_named(x) for x in w) for c, w in uses[:3])
        L.append(f'  {s} returns +{", +".join(hx(o) for o in rets)}; callers use the result: {u}')
    return L[:12]


def needs_p2(ctx, cname, p1c):
    if len(p1c) < len(nonvptr_fields(ctx.classes[cname])):
        return True
    if ctx.headers.get(cname):
        return True
    mod = (ctx.classes[cname]['module'] or '').split('/')[0]
    if mod in ('GlassBox', 'SimCity', 'Spark'):
        return True
    for e in p1c.values():
        if e['confidence'] != 'high' or is_generic(e['name']) or e.get('fix'):
            return True
    return False


def cmd_build_p2(a):
    ctx = Ctx(a.out)
    p1 = json.load(open(rp(a.out, 'p1', 'names.json')))
    post = json.load(open(rp(a.out, 'post_calls.json'))) if os.path.exists(rp(a.out, 'post_calls.json')) else {}
    reqs, index = [], {}
    sel = 0
    for ci, cname in enumerate(ctx.targets):
        p1c = p1.get(cname, {})
        if not needs_p2(ctx, cname, p1c):
            continue
        sel += 1
        context, chunks, fields = dossier_chunks(ctx, cname, chunk_fields=60, chunk_chars=80_000)
        rel = related_tables(ctx, cname, p1)
        gu = getter_usage(ctx, cname, post)
        table = ['PASS-1 TABLE (offset -> name [confidence] reason):']
        for f in fields:
            e = p1c.get(f['offset'])
            if e:
                flag = ' GENERIC' if is_generic(e['name']) else ''
                fix = f' (mechanical fix: {e["fix"]}; model said {e["orig"]})' if e.get('fix') else ''
                table.append(f'  +{f["offset"]} -> {e["name"]} [{e["confidence"]}{flag}] {e["reason"]}{fix}')
            else:
                table.append(f'  +{f["offset"]} -> (missing in pass 1)')
        extra = []
        if rel:
            extra.append('RELATED CLASSES:\n' + '\n'.join('  ' + x for x in rel))
        if gu:
            extra.append('GETTER RESULT USAGE IN CALLERS:\n' + '\n'.join(gu))
        ctx2 = context + '\n' + '\n'.join(table) + ('\n' + '\n'.join(extra) if extra else '')
        for k, ch in enumerate(chunks):
            cid = f'p2-{ci:04d}-{k}'
            user = build_user(ctx2, ch, fields, k, len(chunks)).replace('FIELDS TO NAME', 'FIELDS TO REVIEW')
            mt = min(64000, 8000 + 170 * len(ch))
            reqs.append(make_request(cid, SYSTEM_P2, user, mt, a.effort))
            index[cid] = {'class': cname, 'offsets': [f['offset'] for f, _ in ch]}
    paths = write_parts(reqs, rp(a.out, 'p2'), 'requests')
    json.dump(index, open(rp(a.out, 'p2', 'index.json'), 'w'), indent=0, sort_keys=True)
    tin, tout, cost = estimate(reqs, think=2500)
    nf = sum(len(v['offsets']) for v in index.values())
    print(f'P2: {sel} classes, {nf} campos, {len(reqs)} requisições em {len(paths)} partes; '
          f'estimativa {tin:,} in / {tout:,} out → US$ {cost:.2f}')


# ---------------------------------------------------------------------------------------------
# Consolidação final

def cmd_consolidate(a):
    ctx = Ctx(a.out, need_scan=False)
    p1 = json.load(open(rp(a.out, 'p1', 'names.json')))
    idx2 = json.load(open(rp(a.out, 'p2', 'index.json'))) if os.path.exists(rp(a.out, 'p2', 'index.json')) else {}
    raw2, st2 = parse_results(sorted(glob.glob(rp(a.out, 'p2', 'requests_part*_results.jsonl'))), idx2)
    final = {}
    changes = []
    for cname in ctx.targets:
        merged = {}
        for off, e in p1.get(cname, {}).items():
            merged[off] = {'name': e['orig'] if 'orig' in e else e['name'], 'confidence': e['confidence'],
                           'reason': e['reason'], 'p1': e['name'], 'pass': 1, 'cid': e['cid']}
        for off, e in raw2.get(cname, {}).items():
            base = merged.get(off, {})
            merged[off] = {'name': e['name'], 'confidence': e['confidence'], 'reason': e['reason'],
                           'p1': base.get('p1'), 'pass': 2, 'cid': e['cid']}
        if not merged:
            continue
        final[cname] = finalize_class(ctx, cname, merged)
    # Herança: campo próprio no intervalo de uma base que tem nome P2/P1 no mesmo offset relativo e
    # mesma largura → reutiliza o nome da base (consistência), salvo colisão.
    inh_fix = 0
    for cname in sorted(final):
        c = ctx.classes[cname]
        widths = {f['offset']: f['width'] for f in c['fields']}
        for b, bo in ctx.bases_chain(cname):
            if b not in final:
                continue
            bw = {f['offset']: f['width'] for f in ctx.classes[b]['fields']}
            taken = {e['name'] for e in final[cname].values()}
            for boff, be in final[b].items():
                off = hx(parse_off(boff) + bo)
                e = final[cname].get(off)
                if not e or e['name'] == be['name'] or widths.get(off) != bw.get(boff):
                    continue
                if be['name'] in taken:
                    continue
                taken.discard(e['name'])
                e['inherited_from'] = b
                e['before_inherit'] = e['name']
                e['name'] = be['name']
                taken.add(be['name'])
                inh_fix += 1
    for cname, v in final.items():
        for off, e in v.items():
            if e.get('p1') and e['p1'] != e['name'] and e['pass'] == 2:
                changes.append((cname, off, e['p1'], e['name']))
    json.dump(final, open(rp(a.out, 'final.json'), 'w'), indent=1, sort_keys=True)
    n = sum(len(v) for v in final.values())
    conf = collections.Counter(e['confidence'] for v in final.values() for e in v.values())
    gen = sum(1 for v in final.values() for e in v.values() if is_generic(e['name']))
    print(f'final: {len(final)} classes, {n} campos; confiança {dict(conf)}; genéricos {gen}; '
          f'P2 mudou {len(changes)} nomes; herança alinhou {inh_fix}; P2 stats {dict(st2)}')


def toml_str(v):
    return json.dumps(v, ensure_ascii=False)


def cmd_write_toml(a):
    """final.json → metadata/renames.toml (seção [[rename]] nova, approved), com membros herdados dos
    headers propagados da base e unicidade por escopo; const_name/field_type preservados."""
    ctx = Ctx(a.out, need_scan=False)
    final = json.load(open(rp(a.out, 'final.json')))
    # custom_id → batch_id (lido dos resultados de cada lote; o reenvio sobrescreve o original).
    cid_batch = {}
    for p in sorted(glob.glob(rp(a.out, 'p*', 'requests_part*_meta.json'))):
        m = json.load(open(p))
        rpth = p.replace('_meta.json', '_results.jsonl')
        if os.path.exists(rpth):
            for l in open(rpth):
                r = json.loads(l)
                if r['result']['type'] == 'succeeded':
                    cid_batch[r['custom_id']] = m['batch_id']
    metas = {v: v for v in cid_batch.values()}

    def batch_of(cid):
        return cid_batch.get(cid, '?')

    ent = {}  # (scope, from) → dict
    st = collections.Counter()
    for cname in sorted(final):
        for off, e in sorted(final[cname].items(), key=lambda kv: parse_off(kv[0])):
            if off.startswith('-'):
                st['offset_negativo'] += 1
                continue
            conf = e['confidence']
            ev = f'[{conf}] {e["reason"]}'
            if e.get('inherited_from'):
                ev += f' (alinhado à base {e["inherited_from"]}; antes {e["before_inherit"]})'
            alts = [e['p1']] if e.get('p1') and e['p1'] != e['name'] else []
            ent[(cname, f'm_{off}')] = {'to': e['name'], 'evidence': ev, 'alts': alts,
                                        'source': f'naming_v2:p{e["pass"]}:{batch_of(e["cid"])}:{e["cid"]}', 'conf': conf}
    # Membros herdados nos headers: nome da base no offset relativo.
    for h, hd in sorted(ctx.headers.items()):
        bases = ctx.bases_chain(h)
        for k, m in sorted(hd['members'].items(), key=lambda kv: kv[1]['off']):
            if m['vptr'] or not m['inherited'] or (h, k) in ent:
                continue
            b = m['inherited']
            for bn, bo in bases:
                if bn != b:
                    continue
                boff = hx(m['off'] - bo)
                be = final.get(b, {}).get(boff)
                if be:
                    ent[(h, k)] = {'to': be['name'], 'evidence': f'herdado de {b} (+{boff} na base)', 'alts': [],
                                   'source': f'naming_v2:herdado:{b}', 'conf': be['confidence'], 'inh': True}
                    st['herdados_propagados'] += 1
                break
            else:
                st['herdado_sem_base'] += 1
    # Unicidade por escopo, considerando todos os membros do header (inclusive os não renomeados e pads).
    by_scope = collections.defaultdict(list)
    for (sc, fr), e in ent.items():
        by_scope[sc].append((fr, e))
    for sc, items in by_scope.items():
        hd = ctx.headers.get(sc)
        fixed = set()
        if hd:
            fixed = {k for k in hd['members'] if (sc, k) not in ent}
            if hd['short']:
                fixed.add(hd['short'])
        meths = {method_name(x) for x in ctx.class_methods(sc).values() if x} if sc in ctx.classes else set()
        taken = set(fixed)
        # Herdados primeiro (mantêm o nome da base), depois os próprios por offset.
        for fr, e in sorted(items, key=lambda it: (not it[1].get('inh'), parse_off(it[0][2:]))):
            n = e['to']
            if n in taken or n in meths or n in CPP_KEYWORDS:
                base = n
                n = f'{base}{fr[4:].upper()}'
                k = 2
                while n in taken:
                    n = f'{base}{fr[4:].upper()}x{k}'
                    k += 1
                e['evidence'] += f' (desambiguado: {base} já usado no escopo)'
                st['desambiguados_no_escopo'] += 1
                e['to'] = n
            assert name_ok(n) or e.get('inh'), (sc, fr, n)
            taken.add(n)
    # Grava.
    src = open(rp(OUT, 'renames_before_v2.toml')).read()
    pre = src[:src.index('# --- gerado por sc-migrate aggregate-renames')]
    rest = src[re.search(r'^\[\[const_name\]\]$', src, re.M).start():]
    pre = pre.replace("""#                  e por edição manual (revisão humana muda `proposed` → `approved`).""",
                      """#                  e por edição manual (revisão humana muda `proposed` → `approved`).
#                  Seção [[rename]] atual: tools/sc-migrate/scripts/name_classes.py (naming v2: dossiê por
#                  classe + 2 passadas claude-haiku-5-5 na Batch API; relatório em out/phase5/NAMING_V2_REPORT.md).""")
    L = [pre.rstrip('\n'), '']
    n_ap = len(ent)
    conf = collections.Counter(e['conf'] for e in ent.values())
    L.append(f'# --- naming v2 (name_classes.py): {n_ap} renames `approved` de campos m_0x* ({len(by_scope)} classes) ---')
    L.append(f'# Passada 1 + Passada 2 com claude-haiku-5-5 (Batch API), lotes: {", ".join(sorted(set(metas.values())))}')
    L.append('# Validação mecânica: identificador C++ seguro, sem palavra-chave, sem duplicata no escopo (todos os membros do')
    L.append('# header), sem colisão com métodos da classe, membro existente em classes.json e/ou no header; membros herdados')
    L.append(f'# nos headers recebem o nome da base. Confiança do modelo (no `evidence`): {dict(sorted(conf.items()))}.')
    L.append('# Substitui a seção [[rename]] do aggregate-renames (Haiku 4.5; cópia em out/phase5/naming_v2/renames_before_v2.toml).')
    L.append('')
    for (sc, fr), e in sorted(ent.items(), key=lambda kv: (kv[0][0], parse_off(kv[0][1][2:]))):
        L.append('[[rename]]')
        L.append(f'scope = {toml_str(sc)}')
        L.append(f'from = {toml_str(fr)}')
        L.append(f'to = {toml_str(e["to"])}')
        L.append('status = "approved"')
        hd = ctx.headers.get(sc)
        if hd and fr in hd['members']:
            L.append(f'# header: {hd["rel"]}')
        L.append(f'source = {toml_str(e["source"])}')
        L.append(f'evidence = {toml_str(e["evidence"][:300])}')
        if e['alts']:
            L.append(f'alternatives = {json.dumps(e["alts"], ensure_ascii=False)}  # nome da Passada 1')
        L.append('')
    L.append('# --- const_name / field_type: propostas do aggregate-renames (Haiku 4.5), inalteradas ---')
    L.append('')
    txt = '\n'.join(L) + rest
    out_p = rp(a.toml)
    open(out_p, 'w').write(txt)
    import tomllib
    d = tomllib.loads(txt)
    seen = set()
    for r in d['rename']:
        k = (r['scope'], r['to'])
        assert k not in seen, k
        seen.add(k)
    print(f'{out_p}: {len(d["rename"])} [[rename]] approved em {len(by_scope)} escopos; '
          f'{len(d.get("const_name", []))} const_name, {len(d.get("field_type", []))} field_type preservados; {dict(st)}')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--out', default=OUT)
    ap.add_argument('--key-file', default='out/phase5/.anthropic_key')
    sp = ap.add_subparsers(dest='cmd', required=True)
    s = sp.add_parser('build-p1')
    s.add_argument('--effort', default='medium')
    s = sp.add_parser('smoke')
    s.add_argument('--jsonl', required=True)
    s.add_argument('--n', type=int, default=3)
    s.add_argument('--ids', nargs='*')
    s = sp.add_parser('submit')
    s.add_argument('jsonl', nargs='+')
    s.add_argument('--max-cost-usd', type=float, required=True)
    s.add_argument('--dry-run', action='store_true')
    s = sp.add_parser('fetch')
    s.add_argument('meta', nargs='+')
    s.add_argument('--poll', type=int, default=30)
    s.add_argument('--no-wait', action='store_true')
    s.add_argument('--cost-json')
    s.add_argument('--label', default='batch')
    sp.add_parser('consolidate-p1')
    s = sp.add_parser('build-p2')
    s.add_argument('--effort', default='medium')
    sp.add_parser('consolidate')
    s = sp.add_parser('write-toml')
    s.add_argument('--toml', default='metadata/renames.toml')
    a = ap.parse_args()
    {'build-p1': cmd_build_p1, 'smoke': cmd_smoke, 'submit': cmd_submit, 'fetch': cmd_fetch,
     'consolidate-p1': cmd_consolidate_p1, 'build-p2': cmd_build_p2, 'consolidate': cmd_consolidate,
     'write-toml': cmd_write_toml}[a.cmd](a)


if __name__ == '__main__':
    main()
