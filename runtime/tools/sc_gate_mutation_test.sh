#!/bin/zsh
# sc_gate_mutation_test.sh — P2-6 da auditoria adversária (out/phase5/ADVERSARIAL_AUDIT_PRE_RUST.md):
# teste de mutação REAL do próprio gate de verificação.
#
# Para cada mutação da tabela MUTATIONS (abaixo, no Python embutido):
#   1. copia o .cpp de src/recomp que contém a função para <work>/<id>/ (o repo NUNCA é alterado);
#   2. aplica uma troca literal (find → replace) restrita ao corpo da função `// 0xADDR size=` e exige que
#      o trecho exista (k-ésima ocorrência);
#   3. compila SÓ esse .cpp com as flags do código gerado (D2: as de out/phase3/recomp-build/build.sh) e também
#      a cópia SEM mutação (controle por TU: prova que o método de relink não muda nada);
#   4. relinka um sc_headless temporário: <tu>.o mutado ANTES de libsc_recomp_game.a (o membro original do
#      arquivo não é puxado: o .o define os mesmos símbolos);
#   5. roda o gate em 3 frentes, em paralelo, e compara linha a linha com o oráculo x86_64 (Rosetta 2):
#        G1  C1: cidade gate, 1000 ticks, checkpoint a cada 100, MXCSR 0x1F80   vs out/phase3/gate-oracle-1f80/stdout.txt
#        G2  C2: idem + --script-actions (CreateUnit/DestroyUnit…), ckpt a cada 250 vs out/phase5/multi_city/runs/03/c2_1f80_oracle/stdout.txt
#        G3  DBPF: SimCity_App.package inteiro (2.487 registros, SHA-256)       vs sc_oracle_headless --stage dbpf (gerado no kit)
#        G4  --stage scgame (Onda 2A): o jogo completo, cidade gate, 300 trocas de buffer, checkpoint (save SHA-256) a
#            cada 50                                                           vs sc_oracle_headless --stage scgame (kit)
#            --scgame-dir de MESMO comprimento em todas as rodadas (<work>/g4/NNNNN/ud): o comprimento do caminho
#            da userdata entra no estado do jogo.
#      Cada linha do stdout recebe um carimbo de tempo ao chegar: "segundos até detectar" = do início da rodada
#      até a 1ª linha divergente (ou até a morte do processo, se crashou).
#
# Uso:
#   runtime/tools/sc_gate_mutation_test.sh [--work /tmp/sc_mut_test] [--out out/phase5/wave2a/mutation]
#                                          [--only M01,M02,…] [--rebuild-kit] [--probe] [--gates G1,G2,G3,G4]
#                                          [--par 2]
#   --gates: subconjunto dos gates (padrão: os 4). --par: suítes (mutantes) em paralelo.
#   --probe: em vez das mutações, compila uma variante SEM mutação com uma sonda imediatamente antes do ponto
#            mutado que conta (a) execuções do ponto e (b) "infecções" = execuções em que o valor mutado difere do
#            original (condição PROBE[id]); imprime SC_PROBE no stdout em potências de 2 e no fim de cada gate
#            (G1 e G2). Separa "o gate não vê o efeito" de "a mutação nunca muda o estado neste cenário".
# Saída: <out>/results.tsv, <out>/controls.tsv, <out>/logs/<id>/{g1,g2,g3}.{out,err}, <out>/patches/<id>.diff
#
# Kit (<work>/kit): cópias congeladas de libsc_recomp_game.a, libsc_{manual,shims,runtime,loader}.a de
# out/build-arm64, sc_headless.o compilado da ÁRVORE DE TRABALHO runtime/tools/sc_headless{.cpp,_common.h} (o
# --stage scgame da Onda 2A ainda não está em HEAD; os SHA-256 das cópias ficam em kit/tools/SHA256SUMS) e o
# sc_oracle_headless x86_64 (referências DBPF e scgame). O binário base relinkado do kit tem de reproduzir o
# oráculo em todos os gates antes de qualquer mutação (senão o script aborta).
set -eu
REPO=${0:A:h:h:h}
cd "$REPO"
WORK=/tmp/sc_mut_test
OUT=out/phase5/wave2a/mutation
ONLY=""
REBUILD=0
PROBE=0
GATESEL=G1,G2,G3,G4
PAR=2
while [ $# -gt 0 ]; do
  case "$1" in
    --work) WORK="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --rebuild-kit) REBUILD=1; shift ;;
    --probe) PROBE=1; shift ;;
    --gates) GATESEL="$2"; shift 2 ;;
    --par) PAR="$2"; shift 2 ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "argumento desconhecido: $1" >&2; exit 2 ;;
  esac
done
K=$WORK/kit
CXXGEN="clang++ -arch arm64 -std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_TSO=1 -Wall -Wextra -Wpedantic -Werror -I $REPO/runtime/include"
CITY=/Applications/SimCity.app/Contents/Resources/SimCityData/Cities/city_1_1949944732_134646509_4226517216.egb

# ---- kit -------------------------------------------------------------------------------------------
if [ $REBUILD = 1 ] || [ ! -x $K/sc_headless_base ] || [ ! -s $K/ref/dbpf_oracle.stdout ] || [ ! -s $K/ref/scgame_oracle.stdout ]; then
  echo "[kit] montando $K" >&2
  rm -rf $K; mkdir -p $K/tools $K/ref
  cp runtime/tools/sc_headless_common.h runtime/tools/sc_headless.cpp $K/tools/
  (cd $K/tools && shasum -a 256 sc_headless_common.h sc_headless.cpp > SHA256SUMS)
  cp out/phase3/recomp-build/libsc_recomp_game.a out/build-arm64/libsc_manual.a out/build-arm64/libsc_shims.a \
     out/build-arm64/libsc_runtime.a out/build-arm64/libsc_loader.a $K/
  cp out/build-x86_64/sc_oracle_headless $K/
  /usr/bin/c++ -O2 -g -DNDEBUG -std=c++20 -arch arm64 -Wpedantic -fno-strict-aliasing -fwrapv -ffp-contract=off -Wall -Wextra -Werror \
    -I$K/tools -I$REPO/runtime/include -I$REPO/runtime/src -I$REPO/runtime/src/shims -I$REPO/src/manual \
    -c $K/tools/sc_headless.cpp -o $K/sc_headless.o
  (cd $K && /usr/bin/c++ -O2 -g -arch arm64 sc_headless.o libsc_recomp_game.a libsc_manual.a libsc_shims.a libsc_runtime.a \
     libsc_loader.a -framework CoreFoundation -o sc_headless_base 2>&1 | grep -v 'duplicate libraries' || true)
  $K/sc_oracle_headless --stage dbpf --deterministic --quiet > $K/ref/dbpf_oracle.stdout 2> $K/ref/dbpf_oracle.stderr
  rm -rf $WORK/g4/00000; mkdir -p $WORK/g4/00000/out
  $K/sc_oracle_headless --stage scgame --deterministic --city Cities/${CITY:t} --frames 300 --checkpoint-every 50 \
    --scgame-dir $WORK/g4/00000/ud --out-dir $WORK/g4/00000/out > $K/ref/scgame_oracle.stdout 2> $K/ref/scgame_oracle.stderr
  grep -q '^result=ok' $K/ref/scgame_oracle.stdout || { echo "[kit] oráculo scgame falhou" >&2; exit 1; }
fi
mkdir -p "$OUT"

export REPO WORK OUT ONLY K CXXGEN CITY PROBE GATESEL PAR
exec python3 -I - <<'PYEOF'
import os, re, subprocess, sys, threading, time, difflib, shutil
from concurrent.futures import ThreadPoolExecutor

REPO, WORK, OUT, ONLY, K, CXXGEN, CITY = (os.environ[k] for k in ('REPO', 'WORK', 'OUT', 'ONLY', 'K', 'CXXGEN', 'CITY'))
OUT = os.path.join(REPO, OUT) if not OUT.startswith('/') else OUT

# ---- tabela de mutações ------------------------------------------------------------------------------
# (id, classe, arquivo em src/recomp, endereço, função, ocorrência k (1 = 1ª), find, replace, descrição)
# classe "exec": função executada pelo gate (out/phase5/coverage/baseline_coverage_pcs.txt; CreateUnit pelo C2).
# classe "dead": função NUNCA executada pelo gate nem pelo corpus C1+C2+C4 (P2-6 pede as duas populações);
#   a mutação é __builtin_trap() na entrada do adaptador E do corpo nativo: se a função rodasse, o processo morreria.
TRAP = '__TRAP__'
MUTATIONS = [
 ('M01', 'exec', 'GlassBox/GBLib/source/GBEcoMap.cpp', '1003e6bf0', 'GB::cEcoMap::DiffuseOnly', 1,
  'rdx = static_cast<uint32_t>(sc_sar<uint32_t>(static_cast<uint32_t>(rdx), 3u));',
  'rdx = static_cast<uint32_t>(sc_sar<uint32_t>(static_cast<uint32_t>(rdx), 2u));',
  'constante de difusão: fluxo (Δ/8) → (Δ/4) no 1º vizinho (sar 3 → sar 2)'),
 ('M02', 'exec', 'GlassBox/GBLib/source/GBEcoGame.cpp', '1003aab10', 'GB::cEcoGame::UpdateBySimTicks', 1,
  'if (sc::field_get<uint8_t>(self, off::mbSimUpdatePending) != 0) {',
  'if (sc::field_get<uint8_t>(self, off::mbSimUpdatePending) == 0) {',
  'condição invertida: mbSimUpdatePending != 0 → == 0'),
 ('M03', 'exec', 'GlassBox/GBLib/source/GBEcoUnit.cpp', '10041f050', 'GB::cEcoUnit::RunRule', 1,
  'rax = static_cast<uint64_t>(rax | sc_load64(rdx + rcx + 0x18ull));',
  'rax = static_cast<uint64_t>(rax ^ sc_load64(rdx + rcx + 0x18ull));',
  'mnRuleRunStamp: OR → XOR ao ligar os bits de estado da regra (troca de opcode)'),
 ('M04', 'exec', 'GlassBox/GBLib/source/GBEcoRules.cpp', '100403d40', 'GB::cEcoRuleSet::BuildIDMaps', 1,
  'r14 = 0xd37a6f4de9bd37a7ull;', 'r14 = 0xd37a6f4de9bd37a5ull;',
  'divisão mágica exata (÷sizeof regra): 1 bit do inverso multiplicativo'),
 ('M05', 'exec', 'Core/UTFKernel/UTFFoundation/source/EACompression.cpp', '10014c390', 'EA::Refpack::InflateBuf (DBPF)', 1,
  'sc_store8(rdi + rsi, static_cast<uint8_t>(rcx));', 'sc_store8(rdi + rsi, static_cast<uint8_t>(rcx + 1u));',
  'RefPack: +1 nos 1–3 literais finais do código de parada (só o fim de cada registro comprimido)'),
 ('M06', 'exec', 'GlassBox/GBLib/source/GBEcoGame.cpp', '1003a6cf0', 'GB::cEcoGame::CreateUnit(int, cSPTransform const&, unsigned)', 1,
  'r9 = 0x1u;', 'r9 = 0x0u;',
  'ação de CreateUnit: FinishCreatingUnit(…, bool = true → false)'),
 ('M07', 'exec', 'GlassBox/GBLib/source/GBEcoBinSet.cpp', '100392800', 'GB::cEcoBinSet::OnRuleSuccess', 1,
  'rdx = static_cast<uint32_t>(rdx) + 1u;', 'rdx = static_cast<uint32_t>(rdx) + 2u;',
  'contador de sucesso da regra +1 → +2'),
 ('M08', 'exec', 'GlassBox/GBLib/source/GBEcoHistory.cpp', '1003db4e0', 'GB::cEcoHistory::Write', 1,
  '0xcccccccdu', '0xcccccccbu',
  'save: divisão mágica ÷5 do nº de fatos gravado (1 bit do inverso)'),
 ('M09', 'exec', 'GlassBox/GBLib/source/GBEcoGame.cpp', '1003cfd90', 'eastl::quick_sort<GB::cRunMapRuleInfo*, cMapRuleSort>', 1,
  'if (static_cast<int32_t>(rdx) >= static_cast<int32_t>(sc_load32(rbx + rsi + 0xfffffffffffffff0ull))) {',
  'if (static_cast<int32_t>(rdx) > static_cast<int32_t>(sc_load32(rbx + rsi + 0xfffffffffffffff0ull))) {',
  'ordenação das regras de mapa: comparação >= → > (jge→jg; muda a ordem de chaves iguais)'),
 ('M10', 'exec', 'GlassBox/GBLib/source/GBEcoGame.cpp', '1003ae4e0', 'GB::cEcoGame::RunGlobalRules', 1,
  'r8 = static_cast<uint32_t>(sc_cvttss2si32(sc_xf32(xmm2, 0), ctx->mxcsr));',
  'r8 = static_cast<uint32_t>(sc_cvtss2si32(sc_xf32(xmm2, 0), ctx->mxcsr));',
  'nº de regras globais por tick: cvttss2si (trunca) → cvtss2si (arredonda)'),
 ('B01', 'dead', 'SimCity/SCTransport/source/SCTransportPathRoute.cpp', '10001a900', 'SC::cVehiclePathPool::AddSink', 0, TRAP, TRAP,
  '__builtin_trap() na entrada'),
 ('B02', 'dead', 'SimCity/SCTransport/source/SCTransportPathRoute.cpp', '10001adb0', 'SC::cVehiclePathPool::DistancesAtSegmentAndDir', 0, TRAP, TRAP,
  '__builtin_trap() na entrada'),
 ('B03', 'dead', 'SimCity/SCTransport/source/SCTransportPathRoute.cpp', '10001b450', 'SC::cVehiclePathPool::PropagateDistances', 0, TRAP, TRAP,
  '__builtin_trap() na entrada'),
 ('B04', 'dead', 'SimCity/SCTransport/source/SCTransportPathRoute.cpp', '10001b9e0', 'SC::cVehiclePathPool::UpdateAdjacentVertices', 0, TRAP, TRAP,
  '__builtin_trap() na entrada'),
]
if ONLY:
    want = set(ONLY.split(','))
    MUTATIONS = [m for m in MUTATIONS if m[0] in want]

GATES = {
    'G1': (['--stage', 'ecogame', '--deterministic', '--quiet', '--city', CITY, '--ticks', '1000', '--checkpoint-every', '100', '--mxcsr', '0x1F80'],
           os.path.join(REPO, 'out/phase3/gate-oracle-1f80/stdout.txt')),
    'G2': (['--stage', 'ecogame', '--deterministic', '--quiet', '--city', CITY, '--ticks', '1000', '--checkpoint-every', '250', '--mxcsr', '0x1F80', '--script-actions'],
           os.path.join(REPO, 'out/phase5/multi_city/runs/03/c2_1f80_oracle/stdout.txt')),
    'G3': (['--stage', 'dbpf', '--deterministic', '--quiet'], os.path.join(K, 'ref/dbpf_oracle.stdout')),
    'G4': (['--stage', 'scgame', '--deterministic', '--city', 'Cities/' + os.path.basename(CITY), '--frames', '300', '--checkpoint-every', '50',
            '--scgame-dir', '{SGDIR}/ud', '--out-dir', '{SGDIR}/out'], os.path.join(K, 'ref/scgame_oracle.stdout')),
}
GATES = {g: v for g, v in GATES.items() if g in os.environ.get('GATESEL', 'G1,G2,G3,G4').split(',')}
PAR = int(os.environ.get('PAR', '2'))
_sg_lock = threading.Lock()
_sg_next = [0]
def sg_dir():
    # diretório de userdata com comprimento FIXO (<work>/g4/NNNNN): o comprimento do caminho entra no estado
    with _sg_lock:
        _sg_next[0] += 1
        d = os.path.join(WORK, 'g4', '%05d' % _sg_next[0])
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(os.path.join(d, 'out'))
    return d
REF = {g: open(p).read().splitlines() for g, (_, p) in GATES.items()}

def log(*a):
    print(*a, file=sys.stderr, flush=True)

# ---- mutação -------------------------------------------------------------------------------------------
HDR = re.compile(r'^// 0x([0-9a-f]+) size=', re.M)
def func_region(txt, addr):
    m = re.search(r'^// 0x%s size=' % addr, txt, re.M)
    if not m:
        raise SystemExit('função 0x%s não encontrada' % addr)
    n = HDR.search(txt, m.end())
    return m.start(), (n.start() if n else len(txt))

def mutate(txt, addr, k, find, repl):
    a, b = func_region(txt, addr)
    body = txt[a:b]
    if find == TRAP:
        # adaptador extern "C" e corpo nativo static: trap logo depois da chave de abertura
        new, n = re.subn(r'^((?:extern "C" void sc_fn_%s\(CpuCtx \*ctx\)|static [^\n]*\)) \{)$' % addr,
                         r'\1 __builtin_trap();', body, flags=re.M)
        if n == 0:
            raise SystemExit('TRAP: nenhuma entrada em 0x%s' % addr)
        return txt[:a] + new + txt[b:], n
    idx = -1
    for _ in range(k):
        idx = body.find(find, idx + 1)
        if idx < 0:
            raise SystemExit('0x%s: ocorrência %d de %r não encontrada' % (addr, k, find))
    new = body[:idx] + repl + body[idx + len(find):]
    return txt[:a] + new + txt[b:], 1

def run(cmd, **kw):
    r = subprocess.run(cmd, shell=isinstance(cmd, str), capture_output=True, text=True, **kw)
    return r.returncode, r.stdout + r.stderr

def build(tag, src_rel, text):
    d = os.path.join(WORK, tag)
    os.makedirs(d, exist_ok=True)
    cpp = os.path.join(d, os.path.basename(src_rel))
    with open(cpp, 'w') as f:
        f.write(text)
    obj = cpp[:-4] + '.o'
    t0 = time.monotonic()
    rc, o = run('%s -c %s -o %s' % (CXXGEN, cpp, obj))
    if rc:
        raise SystemExit('%s: compilação falhou:\n%s' % (tag, o[-3000:]))
    tc = time.monotonic() - t0
    exe = os.path.join(d, 'sc_headless_mut')
    t1 = time.monotonic()
    rc, o = run('cd %s && /usr/bin/c++ -O2 -g -arch arm64 %s/sc_headless.o %s libsc_recomp_game.a libsc_manual.a libsc_shims.a '
                'libsc_runtime.a libsc_loader.a -framework CoreFoundation -o %s' % (K, K, obj, exe))
    if rc:
        raise SystemExit('%s: link falhou:\n%s' % (tag, o[-3000:]))
    return obj, exe, tc, time.monotonic() - t1

# ---- gate com carimbo de tempo por linha -----------------------------------------------------------------
def run_gate(exe, g, logdir):
    args, _ = GATES[g]
    if any('{SGDIR}' in a for a in args):
        sd = sg_dir()
        args = [a.replace('{SGDIR}', sd) for a in args]
    ref = REF[g]
    t0 = time.monotonic()
    p = subprocess.Popen([exe] + args, cwd=REPO, stdout=subprocess.PIPE, stderr=open(os.path.join(logdir, g + '.err'), 'w'), text=True)
    lines, first = [], None
    with open(os.path.join(logdir, g + '.out'), 'w') as fo:
        for line in p.stdout:
            t = time.monotonic() - t0
            line = line.rstrip('\n')
            fo.write('%.3f\t%s\n' % (t, line))
            i = len(lines)
            lines.append(line)
            if first is None and (i >= len(ref) or ref[i] != line):
                first = (i, line, ref[i] if i < len(ref) else '<fim da referência>', t)
    rc = p.wait()
    total = time.monotonic() - t0
    if first is None and len(lines) != len(ref):
        i = len(lines)
        first = (i, '<processo terminou (rc %d)>' % rc, ref[i] if i < len(ref) else '', total)
    return dict(gate=g, rc=rc, crashed=rc < 0 or (rc not in (0,) and first is not None and len(lines) < len(ref)),
                first=first, total=total, nlines=len(lines))

def run_suite(exe, logdir):
    os.makedirs(logdir, exist_ok=True)
    with ThreadPoolExecutor(len(GATES)) as ex:
        res = list(ex.map(lambda g: run_gate(exe, g, logdir), GATES))
    return {r['gate']: r for r in res}

def key_of(line):
    return line.split('=', 1)[0] if '=' in line else line[:40]


# Condição de infecção por mutação (expressão C++ no ponto mutado, antes da instrução original).
PROBE = {
 'M01': 'sc_sar<uint32_t>(static_cast<uint32_t>(rdx), 3u) != sc_sar<uint32_t>(static_cast<uint32_t>(rdx), 2u)',
 'M02': 'sc::field_get<uint8_t>(self, off::mbSimUpdatePending) == 0',
 'M03': '(rax & sc_load64(rdx + rcx + 0x18ull)) != 0',
 'M04': 'true',
 'M05': 'true',
 'M06': 'true',
 'M07': 'true',
 'M08': 'static_cast<uint32_t>(rax) != 0',
 'M09': 'static_cast<int32_t>(rdx) == static_cast<int32_t>(sc_load32(rbx + rsi + 0xfffffffffffffff0ull))',
 'M10': 'sc_cvttss2si32(sc_xf32(xmm2, 0), ctx->mxcsr) != sc_cvtss2si32(sc_xf32(xmm2, 0), ctx->mxcsr)',
}
def probe_text(txt, mid, addr, k, find):
    a, b = func_region(txt, addr)
    body = txt[a:b]
    idx = -1
    for _ in range(k):
        idx = body.find(find, idx + 1)
    ls = body.rfind('\n', 0, idx) + 1
    ind = body[ls:len(body[:ls]) + (len(body[ls:]) - len(body[ls:].lstrip(' ')))]
    pr = ('%s{ static unsigned long long sc_pr_n = 0, sc_pr_i = 0; ++sc_pr_n; const bool sc_pr_inf = (%s); if (sc_pr_inf) ++sc_pr_i; '
          'if ((sc_pr_n & (sc_pr_n - 1)) == 0 || (sc_pr_inf && (sc_pr_i & (sc_pr_i - 1)) == 0)) '
          '__builtin_printf("SC_PROBE %s n=%%llu infect=%%llu\\n", sc_pr_n, sc_pr_i); }\n') % (ind, PROBE[mid], mid)
    return txt[:a] + body[:ls] + pr + body[ls:] + txt[b:]

if os.environ.get('PROBE') == '1':
    pj = []
    for m in MUTATIONS:
        mid, cls, tu, addr, fn, k, find, repl, desc = m
        if mid not in PROBE:
            continue
        pj.append(('probe_' + mid, tu, probe_text(open(os.path.join(REPO, 'src/recomp', tu)).read(), mid, addr, k, find), mid))
    with ThreadPoolExecutor(8) as ex:
        bl = list(ex.map(lambda j: build(j[0], j[1], j[2]), pj))
    rows = []
    for (tag, tu, _, mid), (obj, exe, _, _) in zip(pj, bl):
        res = {}
        for g in ('G1', 'G2'):
            r = subprocess.run([exe] + GATES[g][0], cwd=REPO, capture_output=True, text=True)
            last = [l for l in r.stdout.splitlines() if l.startswith('SC_PROBE')]
            n = i = 0
            for l in last:
                mm = re.search(r'n=(\d+) infect=(\d+)', l)
                n, i = max(n, int(mm.group(1))), max(i, int(mm.group(2)))
            # sem SC_PROBE = ponto nunca executado; com: n/i são cotas inferiores exatas na última potência de 2
            ckpt_same = [l for l in r.stdout.splitlines() if not l.startswith('SC_PROBE')] == REF[g]
            res[g] = (n, i, ckpt_same, r.returncode)
        rows.append((mid, res))
        log('[probe %s] G1 n>=%d infect>=%d (gate %s) | G2 n>=%d infect>=%d (gate %s)' % (
            mid, res['G1'][0], res['G1'][1], 'igual' if res['G1'][2] else 'DIFERE', res['G2'][0], res['G2'][1], 'igual' if res['G2'][2] else 'DIFERE'))
    pp = os.path.join(OUT, 'probe.tsv' if not ONLY else 'probe_%s.tsv' % ONLY.replace(',', '_'))
    with open(pp, 'w') as f:
        f.write('id\tG1_exec_min\tG1_infect_min\tG2_exec_min\tG2_infect_min\tsonda_preserva_gate\n')
        for mid, res in rows:
            f.write('%s\t%d\t%d\t%d\t%d\t%s\n' % (mid, res['G1'][0], res['G1'][1], res['G2'][0], res['G2'][1],
                                                 'sim' if res['G1'][2] and res['G2'][2] else 'NAO'))
    print('sondas: %s' % pp)
    sys.exit(0)

# ---- 0. controle do kit -----------------------------------------------------------------------------------
os.makedirs(os.path.join(OUT, 'logs'), exist_ok=True)
os.makedirs(os.path.join(OUT, 'patches'), exist_ok=True)
log('[controle] binário base do kit vs oráculo (%s)' % '/'.join(GATES))
base = run_suite(os.path.join(K, 'sc_headless_base'), os.path.join(OUT, 'logs', 'base'))
for g, r in base.items():
    if r['first'] is not None or r['rc'] != 0:
        raise SystemExit('[controle] base diverge do oráculo em %s: %r' % (g, r['first']))
log('[controle] base == oráculo em %s (%s s)' % ('/'.join(GATES), ' / '.join('%.1f' % base[g]['total'] for g in GATES)))

# ---- 1. compilar (paralelo): controle sem mutação por TU + mutantes ---------------------------------------
tus = sorted({m[2] for m in MUTATIONS})
orig = {tu: open(os.path.join(REPO, 'src/recomp', tu)).read() for tu in tus}
jobs = []
for tu in tus:
    jobs.append(('ctl_' + os.path.basename(tu)[:-4], tu, orig[tu], None))
for m in MUTATIONS:
    mid, cls, tu, addr, fn, k, find, repl, desc = m
    new, n = mutate(orig[tu], addr, k, find, repl)
    patch = ''.join(difflib.unified_diff(orig[tu].splitlines(True), new.splitlines(True), 'a/src/recomp/' + tu, 'b/src/recomp/' + tu, n=2))
    with open(os.path.join(OUT, 'patches', mid + '.diff'), 'w') as f:
        f.write(patch)
    jobs.append((mid, tu, new, m))
log('[build] %d compilações (%d TUs de controle + %d mutantes)' % (len(jobs), len(tus), len(MUTATIONS)))
built = {}
with ThreadPoolExecutor(min(8, len(jobs))) as ex:
    for (tag, tu, txt, m), r in zip(jobs, ex.map(lambda j: build(j[0], j[1], j[2]), jobs)):
        built[tag] = r
        log('[build] %s: compilado em %.1f s, link %.1f s' % (tag, r[2], r[3]))

def same_obj(a, b):
    return open(a, 'rb').read() == open(b, 'rb').read()

# ---- 2. controles por TU (relink do .o sem mutação = gate idêntico) ----------------------------------------
ctl_rows = []
with ThreadPoolExecutor(PAR) as ex:
    ctl_res = dict(zip(tus, ex.map(lambda tu: run_suite(built['ctl_' + os.path.basename(tu)[:-4]][1],
                                                         os.path.join(OUT, 'logs', 'ctl_' + os.path.basename(tu)[:-4])), tus)))
for tu in tus:
    r = ctl_res[tu]
    ok = all(x['first'] is None and x['rc'] == 0 for x in r.values())
    ctl_rows.append((tu, 'IDENTICO' if ok else 'DIVERGE', '%.1f' % max(x['total'] for x in r.values())))
    log('[controle] %s: %s' % (tu, ctl_rows[-1][1]))
    if not ok:
        raise SystemExit('controle sem mutação divergiu em %s — método de relink inválido' % tu)
with open(os.path.join(OUT, 'controls.tsv'), 'w') as f:
    f.write('tu\tresultado\tsegundos\n')
    for row in ctl_rows:
        f.write('\t'.join(row) + '\n')

# ---- 3. mutantes ------------------------------------------------------------------------------------------
rows = []
with ThreadPoolExecutor(PAR) as ex:
    mut_res = dict(zip([m[0] for m in MUTATIONS], ex.map(lambda m: run_suite(built[m[0]][1], os.path.join(OUT, 'logs', m[0])), MUTATIONS)))
for m in MUTATIONS:
    mid, cls, tu, addr, fn, k, find, repl, desc = m
    obj, exe, tc, tl = built[mid]
    ctl_obj = built['ctl_' + os.path.basename(tu)[:-4]][0]
    obj_changed = not same_obj(obj, ctl_obj)
    r = mut_res[mid]
    hits = [x for x in r.values() if x['first'] is not None]
    detected = bool(hits)
    crashed = any(x['rc'] < 0 or (x['rc'] != 0) for x in r.values())
    if hits:
        h = min(hits, key=lambda x: x['first'][3])
        first_gate, first_key, t_det = h['gate'], key_of(h['first'][2]) if not h['first'][1].startswith('<') else key_of(h['first'][2]) + ' (processo morreu)', h['first'][3]
        got, exp = h['first'][1], h['first'][2]
    else:
        first_gate = first_key = got = exp = '-'
        t_det = None
    per_gate = ' '.join('%s:%s' % (g, ('DIVERGE@%s' % key_of(x['first'][2]) if x['first'] else 'igual') + ('(rc%d)' % x['rc'] if x['rc'] else ''))
                        for g, x in sorted(r.items()))
    total = max(x['total'] for x in r.values())
    rows.append(dict(id=mid, classe=cls, funcao=fn, addr='0x' + addr, arquivo='src/recomp/' + tu, mudanca=desc,
                     obj_mudou='sim' if obj_changed else 'NAO', detectada='SIM' if detected else 'nao', crash='sim' if crashed else 'nao',
                     primeiro_gate=first_gate, primeiro_fato=first_key, seg_ate_detectar='%.2f' % t_det if t_det is not None else '-',
                     seg_total='%.2f' % total, por_gate=per_gate, obtido=got[:160], esperado=exp[:160]))
    log('[%s] %s %s → %s (%s) %s' % (mid, cls, fn, rows[-1]['detectada'], per_gate, rows[-1]['seg_ate_detectar']))

cols = ['id', 'classe', 'funcao', 'addr', 'arquivo', 'mudanca', 'obj_mudou', 'detectada', 'crash', 'primeiro_gate', 'primeiro_fato',
        'seg_ate_detectar', 'seg_total', 'por_gate', 'obtido', 'esperado']
res_path = os.path.join(OUT, 'results.tsv' if not ONLY else 'results_%s.tsv' % ONLY.replace(',', '_'))
with open(res_path, 'w') as f:
    f.write('\t'.join(cols) + '\n')
    for r in rows:
        f.write('\t'.join(str(r[c]).replace('\t', ' ') for c in cols) + '\n')
ex = [r for r in rows if r['classe'] == 'exec']
dd = [r for r in rows if r['classe'] == 'dead']
print('mutações executadas detectadas: %d/%d' % (sum(r['detectada'] == 'SIM' for r in ex), len(ex)))
print('mutações em código não executado detectadas: %d/%d' % (sum(r['detectada'] == 'SIM' for r in dd), len(dd)))
for g in GATES:
    print('  %s detectou: %s' % (g, ', '.join(r['id'] for r in rows if (g + ':DIVERGE') in r['por_gate']) or '-'))
print('resultados: %s' % res_path)
PYEOF
