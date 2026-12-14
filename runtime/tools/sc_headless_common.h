/*
 * sc_headless_common.h — Fase 3: harness headless compartilhado por sc_headless (arm64, código levantado
 * de libsc_recomp_game.a) e sc_oracle_headless (x86_64 sob Rosetta 2, __text original; D9).
 *
 * Fonte única (D9): CLI, carga (ScLoader + sc_make_data_resolver), shims (sc_register_all_headless_shims),
 * alocador guest no EH, os 374 __mod_init_func e os estágios `dbpf`/`ecogame` são idênticos nos dois
 * lados; só muda o "backend" (como as tabelas de dispatch são montadas e o que se instala depois do
 * ScRuntime: nada no arm64; trampolins nos slots de import + unwind no oráculo).
 *
 * Todo endereço do jogo usado aqui vem de out/phase3/boot_analysis.md (guest, 0x1000…; o harness
 * converte com ScLoader::guest_to_host). Saída padrão = só fatos determinísticos (comparáveis entre
 * os dois processos com `diff`); tempos e progresso vão para stderr.
 *
 *   sc_headless --stage init|dbpf|ecogame|scgame [--bin SimCitysub] [--fixups out/phase1/fixups.bin]
 *               [--data-dir …/SimCityData] [--user-data-dir …/SimCityUserData] [--package <x.package>]
 *               [--city <x.egb|ref-city.save>]
 *               [--ticks 1000] [--checkpoint-every 100] [--mxcsr 0x1F80|0x9F80] [--deterministic]
 *               [--out-dir <dir>] [--max-records N] [--arena-mb 2048] [--skip-setup-resources] [--verbose] [--quiet]
 *               [--script-actions] [--checkpoint-prefix checkpoint] [--tick-offset 0]
 *
 * Verificação da Fase 5 (desligadas por padrão; sem elas a saída é idêntica à da Fase 3):
 *   --script-actions     C2: nos ticks absolutos 50/150/300/500 o estágio ecogame exercita a API do
 *                        GB::cEcoGame com chamadas reais (RefFromUnitSlot vt+0x110, SlotFromUnitRef,
 *                        UnitIsValid/UnitFromSlot, CreateUnit(int, cSPTransform const&, unsigned),
 *                        DestroyUnit(cSlotRef const&) vt+0xf8), escolhendo unidades de forma 100%
 *                        determinística a partir do estado do jogo (igual nos dois lados).
 *   --checkpoint-prefix  nome dos saves e dos fatos (<prefixo>_NNNNNN.egb / <prefixo>.NNNNNN).
 *   --tick-offset N      os rótulos de checkpoint e os ticks das ações usam tick + N (C4: roundtrip
 *                        LoadGame(checkpoint_000500) + 500 ticks → <prefixo>_001000).
 *   --clock-at-start NS  diagnóstico do C4 (--deterministic): antes do 1º tick, avança o relógio
 *                        determinístico dos shims até NS (o valor `clock_ns=` que a rodada contínua grava
 *                        no stderr em cada checkpoint), para separar "estado fora do save" de "estado
 *                        derivado do relógio do processo".
 *
 * Onda 2A (C3, auditoria P0-2) — `--stage scgame`: o JOGO COMPLETO (_main → SC::cSimCityApp, camada SC::)
 * sem janela nos dois lados, sobre o Canvas headless de sc_manual + GL no-op + áudio silencioso:
 *   --city <Cities/city_*.egb>   carga offline (template/box → CreateGame → ClaimBox →
 *                                cGameAppMode::RequestLoadRegionGameOffline) feita pelo harness
 *   --frames N (300)             trocas de buffer até pedir a saída (Canvas::Quit → Shutdown → _main volta)
 *   --checkpoint-every K         a cada K trocas de buffer: estado da cidade + save do GB::cEcoGame da cidade
 *                                ativa (WriteInternal) em <out-dir>/<prefixo>_fNNNNNN.egb
 *   --load-after-frames N (2)    frame do pedido da cidade
 *   --scgame-dir DIR             bundle-sombra/HOME/TMPDIR, recriado a cada rodada (mesmo comprimento nos dois
 *                                lados!); padrão <out-dir>/scgame_ud
 * Ver o bloco "estágio scgame" abaixo e runtime/tools/sc_scgame_gate.sh (gate arm64 × oráculo).
 *
 * Os estágios não são cumulativos além do init: `dbpf` = init + varredura do pacote; `ecogame` =
 * init + boot GlassBox (o pacote é aberto pelo próprio SP::SetupResources); `scgame` = init + _main.
 */
#ifndef SC_HEADLESS_COMMON_H
#define SC_HEADLESS_COMMON_H

#include <limits.h>
#include <pthread.h>
#include <setjmp.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <cinttypes>
#include <csignal>
#include <cstdarg>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <memory>
#include <string>
#include <string_view>
#include <tuple>
#include <utility>
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_runtime.h"
#include "sc_manual_sdl3.h"
#include "sc_shims.h"

/* Cobertura (variante SC_COV=ON): definição forte em runtime/src/sc_cov.cpp; aqui a fraca vazia. */
extern "C" __attribute__((weak, noinline)) void sc_cov_dump(void) {}

namespace schh {

/* ---- endereços guest (boot_analysis.md) ------------------------------------------------------- */
namespace ga {
/* §1 alocador (D3) */
inline constexpr uint64_t kOperatorNew = 0x100005bc0;          /* __Znwm */
inline constexpr uint64_t kOperatorDelete = 0x100001c70;       /* __ZdlPv */
inline constexpr uint64_t kZoneObjectNew = 0x1001aebc0;        /* EA::Allocator::ZoneObject::operator new(size_t) */
inline constexpr uint64_t kZoneObjectNewDbg = 0x1001aec90;     /* ZoneObject::operator new(size_t, char const*, int, int, char const*, int) */
inline constexpr uint64_t kOperatorNewDbg = 0x100004230;       /* operator new(size_t, char const*, int, unsigned, char const*, int) */
/* §2 DBPF */
inline constexpr uint64_t kDbpfCtor = 0x100164310;             /* DatabasePackedFile::DatabasePackedFile(wchar_t const*, ICoreAllocator*) C1 */
inline constexpr uint64_t kDbpfSize = 0x2E8;
inline constexpr uint64_t kResManCtor = 0x10016e400;           /* EA::ResourceMan::Manager::Manager(ICoreAllocator*) */
inline constexpr uint64_t kResManSize = 0x230;
inline constexpr uint64_t kResManSetManager = 0x10016e020;     /* EA::ResourceMan::SetManager(Manager*) */
inline constexpr uint64_t kSpSetResourceManager = 0x10047d930; /* SP::SetResourceManager(Manager*) */
inline constexpr uint64_t kSpInitIDSystem = 0x100489c90;       /* SP::InitIDSystem() */
inline constexpr uint64_t kSpRegisterDirectory = 0x1004868c0;  /* SP::RegisterDirectory(unsigned, wchar_t const*) */
inline constexpr uint64_t kSpSetupResources = 0x1004814d0;     /* SP::SetupResources(wchar_t const*, wchar_t const*, wchar_t const*) */
inline constexpr uint64_t kSpCreatePropertyManager = 0x1004a92c0;
inline constexpr uint64_t kSpSetPropertyManager = 0x10047db60;
inline constexpr uint64_t kSpCreateJobManager = 0x10048c130;
inline constexpr uint64_t kJobManagerInit = 0x10048c540;       /* SP::cJobManager::Init(unsigned mask, void(*)(cJobThread*)) */
inline constexpr uint64_t kSpSetJobManager = 0x10047db70;
inline constexpr uint32_t kDirIdData = 0xa02149;               /* SP::GetDataDir() */
inline constexpr uint32_t kDirIdUser = 0xa02151;               /* diretório do usuário */
/* <usuário>/EcoGame/ (GB::cEcoGame::Init 0x10039c930 = GetDirFromID(0xa02151) + L"EcoGame/"): pacotes de
 * scripts GlassBox (*-Scripts_<versão>.package). GB::InitGameVersions 0x10042c490 varre
 * GetDirFromID(0x8f03c83) ou, se nulo, este (10042cdde) com L"*.package" — é daí que sai
 * (anon)::sGameToVersionInfoMap (B7). Também é o diretório de LoadRegionGame (%ls%s/state.egb). */
inline constexpr uint32_t kDirIdEcoGame = 0x8f03c82;
/* SP::cAppSystem::PreInit 0x10086c7a0 (ordem replicada em stage_ecogame) */
inline constexpr uint64_t kThreadGetThreadId = 0x10015c870;    /* EA::Thread::GetThreadId() */
inline constexpr uint64_t kSpSetMainThreadId = 0x100490df0;    /* SP::SetMainThreadId(unsigned long long) */
inline constexpr uint64_t kSpSetAppProperties = 0x10047db80;   /* SP::SetAppProperties(cDirectPropertyList*) */
inline constexpr uint64_t kAppPropertiesObj = 0x101153920;     /* (anon)::sAppProperties (estático, __DATA) */
inline constexpr uint64_t kSpCreateGarbageMan = 0x100488830;
inline constexpr uint64_t kSpSetGarbageMan = 0x10047dbf0;
inline constexpr uint64_t kCallbackSystemInit = 0x100148ac0;   /* EA::CallbackSystem::Init() */
inline constexpr uint64_t kInitBackgroundThreadEnv = 0x10086f750; /* (anon)::InitBackgroundThreadEnvironment(cJobThread*) */
inline constexpr uint64_t kSpinWaitMultiCore = 0x100fa6f30;    /* EA::ResourceMan::cSpinWaitLock::sMultiCore (bool) */
inline constexpr uint64_t kMsgServerCtor = 0x100178b80;        /* EA::Messaging::Server::Server() C1 */
inline constexpr uint64_t kMsgServerSize = 0x128;
inline constexpr uint64_t kMessagingSetServer = 0x100178a10;   /* EA::Messaging::SetServer(Server*) */
inline constexpr uint64_t kSpSetMessageServer = 0x10047d920;   /* SP::SetMessageServer(Server*) */
inline constexpr uint64_t kAsyncRmCtor = 0x1004b32f0;          /* SP::cAsyncResourceManager::cAsyncResourceManager() C1 */
inline constexpr uint64_t kAsyncRmSize = 0xEF0;
inline constexpr uint64_t kResManSetAsync = 0x10015e990;       /* EA::ResourceMan::SetAsync(IAsync*) */
inline constexpr uint64_t kSpSetAsyncResourceManager = 0x10047dbe0;
inline constexpr uint64_t kSpInitCacheSystem = 0x1004ae890;    /* SP::InitCacheSystem(ResourceMan::Manager*) (sRegistry + LRU) */
/* SP::cAppSystem::Init 0x10086f9c0 */
inline constexpr uint64_t kIdGeneratorCtor = 0x10048b210;      /* SP::cIDGenerator::cIDGenerator() C1 */
inline constexpr uint64_t kIdGeneratorSize = 0x70;
inline constexpr uint64_t kSpSetIDGenerator = 0x10047dbb0;
inline constexpr uint64_t kSpApplyBuiltInPropertySettings = 0x1004c97a0;
/* §3 GlassBox */
inline constexpr uint64_t kGbRegisterRulesResourceFactory = 0x10040f6e0; /* GB::RegisterRulesResourceFactory(bool, bool) */
inline constexpr uint64_t kGbInitGameVersions = 0x10042c490;   /* GB::InitGameVersions(eastl::vector<…>*) */
inline constexpr uint64_t kGameToVersionInfoMap = 0x100fc96f0; /* (anon)::sGameToVersionInfoMap (__bss) */
inline constexpr uint64_t kGbCreateEcoGame = 0x1003c1920;      /* GB::CreateEcoGame() → cEcoGame* (0x2258 B) */
inline constexpr uint64_t kEcoGameWriteInternal = 0x1003ba330; /* GB::cEcoGame::WriteInternal(EA::IO::IStream*) */
inline constexpr uint64_t kFileStreamCtor = 0x1001e0b00;       /* EA::IO::FileStream::FileStream(char const*) C1 */
inline constexpr uint64_t kFileStreamSize = 0xB8;
/* §3b API de unidades do GB::cEcoGame (C2, --script-actions; endereços de out/phase1/symbols.sqlite) */
inline constexpr uint64_t kEgCreateUnitIdx = 0x1003a6cf0;   /* CreateUnit(int tipo, cSPTransform const&, unsigned) → int slot */
inline constexpr uint64_t kEgCreateUnitId = 0x1003a6c50;    /* vt+0xf0 CreateUnit(unsigned id, …) (só conferido na vtable) */
inline constexpr uint64_t kEgDestroyUnitRef = 0x1003a6d50;  /* vt+0xf8 DestroyUnit(cSlotRef const&) */
inline constexpr uint64_t kEgRefFromUnitSlot = 0x1003c1dc0; /* vt+0x110 RefFromUnitSlot(int) const → cSlotRef (8 B em rax) */
inline constexpr uint64_t kEgSlotFromUnitRef = 0x1003c1e10; /* SlotFromUnitRef(cSlotRef const&) const → int */
inline constexpr uint64_t kEgUnitIsValid = 0x1003c21a0;     /* UnitIsValid(int) const → bool */
inline constexpr uint64_t kEgUnitFromSlot = 0x1003c21f0;    /* UnitFromSlot(int) const → cEcoUnit* (0x4a0 B) */
inline constexpr uint64_t kEcoUnitTypeOff = 0x0;            /* cEcoUnit::mnUnitID (índice do tipo em mpScripts) */
inline constexpr uint64_t kEcoUnitTransformOff = 0x30;      /* cEcoUnit::mTransform (cSPTransform, 0x38 B) */
inline constexpr uint64_t kSPTransformSize = 0x38;
} // namespace ga

/* Offsets de vtable (a partir do vptr). */
namespace vt {
/* EA::ResourceMan::DatabasePackedFile (0x100f3fba8) */
inline constexpr uint64_t kDbInit = 0x10, kDbAddRef = 0x28, kDbRelease = 0x30, kDbOpen = 0x50, kDbClose = 0x58,
                          kDbSetLocation = 0x78, kDbGetKeyList = 0x80, kDbOpenRecord = 0x88, kDbCloseRecord = 0x98;
/* EA::ResourceMan::Record (PFRecordRead 0x100f3fec8) */
inline constexpr uint64_t kRecGetStream = 0x38;
/* EA::IO::IStream / FileStream (0x100f41be8) */
inline constexpr uint64_t kStAddRef = 0x10, kStRelease = 0x18, kStClose = 0x38, kStGetSize = 0x40, kStRead = 0x68,
                          kStFlush = 0x70, kFsOpen = 0xa0;
/* EA::ResourceMan::Manager / cIPropertyManager / Messaging::Server: AddRef no slot 2 (PreInit chama vt+0x10 após o ctor) */
inline constexpr uint64_t kComAddRef = 0x10;
/* SP::cPropertyManager (0x100f65380): SetDevMode(bool) vt+0x20, Init() vt+0x28 */
inline constexpr uint64_t kPmSetDevMode = 0x20, kPmInit = 0x28;
/* SP::cJobManager: vt+0x10 = Init(máscara de afinidade, void(*)(cJobThread*)) */
inline constexpr uint64_t kJobInit = 0x10;
/* EA::Messaging::Server: vt+0x28(4, 0) logo após o AddRef no PreInit */
inline constexpr uint64_t kMsgSetup = 0x28;
/* SP::cAsyncResourceManager: AddRef no slot 0 */
inline constexpr uint64_t kAsyncAddRef = 0x00;
/* GB::cEcoGame (0x100f625f0) */
inline constexpr uint64_t kEgRelease = 0x08, kEgInitCore = 0x30, kEgLoadGame = 0x48, kEgUpdateBySimTicks = 0xb0,
                          kEgSimTicks = 0xd0, kEgNumUnitSlots = 0x240, kEgNumValidUnitSlots = 0x248, kEgNumZoneSlots = 0x2a0, kEgNumMaps = 0x228,
                          kEgCreateUnitId = 0xf0, kEgDestroyUnitRef = 0xf8, kEgRefFromUnitSlot = 0x110;
} // namespace vt

/* EA::IO: AccessFlags / CreationDisposition / ShareFlags. */
inline constexpr uint64_t kAccessRead = 1, kAccessWrite = 2;
inline constexpr uint64_t kCDCreateAlways = 2, kCDDefault = 6;
inline constexpr uint64_t kShareRead = 1;

/* D9: hints honrados em arm64 e x86_64/Rosetta 2. */
inline constexpr uint64_t kImageHint = 0x8000000000ull;
inline constexpr uint64_t kArenaHint = 0x8100000000ull;
inline constexpr uint64_t kStackHint = 0x8200000000ull;
/* Arena guest: padrão 2 GB (o maior registro de SimCity_App.package descomprime para 137 MB e a
 * cidade carregada passa de 256 MB); teto = distância até o hint da pilha. */
inline constexpr uint32_t kArenaMbDefault = 2048;
inline constexpr uint32_t kArenaMbMax = uint32_t((kStackHint - kArenaHint) >> 20) - 16;
/* Leitura de registro DBPF em blocos (buffer guest reaproveitado). */
inline constexpr uint64_t kReadChunk = uint64_t(1) << 20;
/* Relógio determinístico avançado por tick (30 Hz). */
inline constexpr uint64_t kTickClockNs = 33333333ull;

/* ---- SHA-256 (FIPS 180-4), sem dependências ---------------------------------------------------- */
class Sha256 {
public:
    Sha256() { reset(); }
    void reset() {
        static constexpr uint32_t kInit[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                                              0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
        std::memcpy(h_, kInit, sizeof h_);
        len_ = 0;
        nbuf_ = 0;
    }
    void update(const void *data, size_t n) {
        const auto *p = static_cast<const uint8_t *>(data);
        len_ += n;
        while (n) {
            const size_t k = std::min(n, size_t(64) - nbuf_);
            std::memcpy(buf_ + nbuf_, p, k);
            nbuf_ += k;
            p += k;
            n -= k;
            if (nbuf_ == 64) {
                block(buf_);
                nbuf_ = 0;
            }
        }
    }
    void update_u64(uint64_t v) {
        uint8_t b[8];
        for (int i = 0; i < 8; ++i) b[i] = uint8_t(v >> (8 * i));
        update(b, 8);
    }
    std::string hex() {
        Sha256 c = *this;
        const uint64_t bits = c.len_ * 8;
        const uint8_t pad80 = 0x80, zero = 0;
        c.update(&pad80, 1);
        while (c.nbuf_ != 56) c.update(&zero, 1);
        uint8_t lb[8];
        for (int i = 0; i < 8; ++i) lb[i] = uint8_t(bits >> (56 - 8 * i));
        c.update(lb, 8);
        static const char *d = "0123456789abcdef";
        std::string s;
        for (uint32_t w : c.h_)
            for (int i = 28; i >= 0; i -= 4) s.push_back(d[(w >> i) & 0xF]);
        return s;
    }

private:
    static uint32_t rotr(uint32_t x, int n) { return (x >> n) | (x << (32 - n)); }
    void block(const uint8_t *b) {
        static constexpr uint32_t k[64] = {
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2};
        uint32_t w[64];
        for (int i = 0; i < 16; ++i)
            w[i] = uint32_t(b[4 * i]) << 24 | uint32_t(b[4 * i + 1]) << 16 | uint32_t(b[4 * i + 2]) << 8 | b[4 * i + 3];
        for (int i = 16; i < 64; ++i) {
            const uint32_t s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
            const uint32_t s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16] + s0 + w[i - 7] + s1;
        }
        uint32_t a = h_[0], bb = h_[1], c = h_[2], d = h_[3], e = h_[4], f = h_[5], g = h_[6], h = h_[7];
        for (int i = 0; i < 64; ++i) {
            const uint32_t t1 = h + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + k[i] + w[i];
            const uint32_t t2 = (rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & bb) ^ (a & c) ^ (bb & c));
            h = g;
            g = f;
            f = e;
            e = d + t1;
            d = c;
            c = bb;
            bb = a;
            a = t1 + t2;
        }
        h_[0] += a;
        h_[1] += bb;
        h_[2] += c;
        h_[3] += d;
        h_[4] += e;
        h_[5] += f;
        h_[6] += g;
        h_[7] += h;
    }
    uint32_t h_[8];
    uint64_t len_;
    uint8_t buf_[64];
    size_t nbuf_;
};

/* ---- opções ------------------------------------------------------------------------------------ */
enum class Stage : int { Init = 0, Dbpf = 1, Ecogame = 2, Scgame = 3 };

inline const char *stage_name(Stage s) {
    switch (s) {
    case Stage::Init: return "init";
    case Stage::Dbpf: return "dbpf";
    case Stage::Ecogame: return "ecogame";
    case Stage::Scgame: return "scgame";
    }
    return "?";
}

struct Options {
    std::string bin = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    std::string fixups = "out/phase1/fixups.bin";
    std::string data_dir = "/Applications/SimCity.app/Contents/Resources/SimCityData";
    std::string user_data_dir; /* vazio → <data-dir>/../SimCityUserData (cSimCityApp::Init sem -devDirs) */
    std::string package; /* vazio → <data-dir>/SimCity_App.package */
    std::string city;    /* vazio → ecogame para depois de InitCore */
    std::string out_dir;
    uint32_t ticks = 1000;
    uint32_t checkpoint_every = 100;
    uint32_t mxcsr = 0x1F80;
    uint32_t max_records = 0; /* dbpf: 0 = todas as chaves */
    uint32_t arena_mb = kArenaMbDefault;
    uint32_t tick_offset = 0;              /* --tick-offset: rótulo = tick + offset */
    uint64_t clock_at_start = 0;           /* --clock-at-start: diagnóstico do C4 (0 = não mexe) */
    std::string checkpoint_prefix = "checkpoint";
    bool script_actions = false;           /* C2 (--script-actions) */
    /* --stage scgame (C3): jogo completo (_main) sobre o Canvas headless de sc_manual */
    uint32_t frames = 300;                 /* --frames: trocas de buffer (Canvas::Tick) até pedir a saída */
    uint32_t load_after_frames = 2;        /* --load-after-frames: quando pedir a cidade (--city) */
    std::string scgame_dir;                /* --scgame-dir: bundle-sombra + HOME/TMPDIR (recriado a cada rodada) */
    std::string gameplay_script;           /* --gameplay-script: none|layers|tools|disasters|all (cobertura SC::) */
    int32_t disaster_idx = -1;             /* --disaster-idx: -1 = todos, >=0 = só o i-ésimo desastre */
    std::string exe_path;                  /* derivado: executável-sombra (_NSGetExecutablePath) */
    bool deterministic = false;
    bool skip_setup_resources = false;
    bool verbose = false;
    bool quiet = false;
    Stage stage = Stage::Init;
};

inline void usage(const char *tool) {
    std::fprintf(stderr,
                 "uso: %s [--stage init|dbpf|ecogame|scgame] [--bin SimCitysub] [--fixups fixups.bin]\n"
                 "        [--data-dir SimCityData] [--user-data-dir SimCityUserData] [--package x.package]\n"
                 "        [--city x.egb|ref-city.save]\n"
                 "        [--ticks N=1000] [--checkpoint-every K=100] [--mxcsr 0x1F80|0x9F80] [--deterministic]\n"
                 "        [--out-dir dir] [--max-records N] [--arena-mb MB=2048] [--skip-setup-resources] [--verbose] [--quiet]\n"
                 "        [--script-actions] [--checkpoint-prefix NAME=checkpoint] [--tick-offset N=0]\n"
                 "        scgame: [--frames N=300] [--load-after-frames N=2] [--scgame-dir DIR] [--gameplay-script none|layers|tools|disasters|all]\n",
                 tool);
}

inline bool parse_u32(const std::string &s, uint32_t *out) {
    if (s.empty()) return false;
    char *end = nullptr;
    errno = 0;
    const unsigned long long v = std::strtoull(s.c_str(), &end, 0);
    if (errno || !end || *end || v > 0xFFFFFFFFull) return false;
    *out = static_cast<uint32_t>(v);
    return true;
}

/* false + *err em erro; *help = true para --help. */
inline bool parse_options(int argc, char **argv, Options *o, std::string *err, bool *help) {
    *help = false;
    for (int i = 1; i < argc; ++i) {
        std::string a = argv[i], val;
        bool has_eq = false;
        if (a.rfind("--", 0) == 0) {
            const size_t eq = a.find('=');
            if (eq != std::string::npos) {
                val = a.substr(eq + 1);
                a = a.substr(0, eq);
                has_eq = true;
            }
        }
        auto next = [&](std::string *dst) -> bool {
            if (has_eq) {
                *dst = val;
                return true;
            }
            if (i + 1 >= argc) {
                *err = a + " sem valor";
                return false;
            }
            *dst = argv[++i];
            return true;
        };
        auto next_u32 = [&](uint32_t *dst) -> bool {
            std::string s;
            if (!next(&s)) return false;
            if (!parse_u32(s, dst)) {
                *err = a + ": número inválido '" + s + "'";
                return false;
            }
            return true;
        };
        if (a == "--help" || a == "-h") {
            *help = true;
            return true;
        } else if (a == "--bin") {
            if (!next(&o->bin)) return false;
        } else if (a == "--fixups") {
            if (!next(&o->fixups)) return false;
        } else if (a == "--data-dir") {
            if (!next(&o->data_dir)) return false;
        } else if (a == "--user-data-dir") {
            if (!next(&o->user_data_dir)) return false;
        } else if (a == "--package") {
            if (!next(&o->package)) return false;
        } else if (a == "--city") {
            if (!next(&o->city)) return false;
        } else if (a == "--out-dir") {
            if (!next(&o->out_dir)) return false;
        } else if (a == "--ticks") {
            if (!next_u32(&o->ticks)) return false;
        } else if (a == "--checkpoint-every") {
            if (!next_u32(&o->checkpoint_every)) return false;
        } else if (a == "--clock-at-start") {
            std::string v;
            if (!next(&v)) return false;
            char *end = nullptr;
            o->clock_at_start = std::strtoull(v.c_str(), &end, 0);
            if (!end || *end) {
                *err = "--clock-at-start: número inválido '" + v + "'";
                return false;
            }
        } else if (a == "--tick-offset") {
            if (!next_u32(&o->tick_offset)) return false;
        } else if (a == "--checkpoint-prefix") {
            if (!next(&o->checkpoint_prefix)) return false;
            if (o->checkpoint_prefix.empty() || o->checkpoint_prefix.find('/') != std::string::npos) {
                *err = "--checkpoint-prefix inválido (vazio ou com '/')";
                return false;
            }
        } else if (a == "--frames") {
            if (!next_u32(&o->frames)) return false;
            if (o->frames == 0) {
                *err = "--frames precisa ser > 0";
                return false;
            }
        } else if (a == "--load-after-frames") {
            if (!next_u32(&o->load_after_frames)) return false;
        } else if (a == "--scgame-dir") {
            if (!next(&o->scgame_dir)) return false;
        } else if (a == "--gameplay-script") {
            if (!next(&o->gameplay_script)) return false;
            if (o->gameplay_script == "none") o->gameplay_script.clear();
            else if (o->gameplay_script != "layers" && o->gameplay_script != "tools" &&
                     o->gameplay_script != "disasters" && o->gameplay_script != "all" &&
                     o->gameplay_script != "deep" && o->gameplay_script != "debug" &&
                     o->gameplay_script != "all_disasters" && o->gameplay_script != "build" &&
                     o->gameplay_script != "build_det") {
                *err = "--gameplay-script desconhecido: " + o->gameplay_script + " (none|layers|tools|disasters|all|deep|debug|all_disasters|build|build_det)";
                return false;
            }
        } else if (a == "--disaster-idx") {
            uint32_t v = 0;
            if (!next_u32(&v)) return false;
            o->disaster_idx = int32_t(v);
        } else if (a == "--script-actions" && !has_eq) {
            o->script_actions = true;
        } else if (a == "--max-records") {
            if (!next_u32(&o->max_records)) return false;
        } else if (a == "--arena-mb") {
            if (!next_u32(&o->arena_mb)) return false;
            if (o->arena_mb < 64 || o->arena_mb > kArenaMbMax) {
                *err = "--arena-mb fora de [64, " + std::to_string(kArenaMbMax) + "]";
                return false;
            }
        } else if (a == "--mxcsr") {
            if (!next_u32(&o->mxcsr)) return false;
            if (o->mxcsr != 0x1F80 && o->mxcsr != 0x9F80) {
                *err = "--mxcsr aceita só 0x1F80 (padrão) ou 0x9F80 (FTZ, gate da Fase 3)";
                return false;
            }
        } else if (a == "--stage") {
            std::string s;
            if (!next(&s)) return false;
            if (s == "init") o->stage = Stage::Init;
            else if (s == "dbpf") o->stage = Stage::Dbpf;
            else if (s == "ecogame") o->stage = Stage::Ecogame;
            else if (s == "scgame") o->stage = Stage::Scgame;
            else {
                *err = "--stage desconhecido: " + s + " (init|dbpf|ecogame|scgame)";
                return false;
            }
        } else if (a == "--deterministic" && !has_eq) {
            o->deterministic = true;
        } else if (a == "--skip-setup-resources" && !has_eq) {
            o->skip_setup_resources = true;
        } else if (a == "--verbose" && !has_eq) {
            o->verbose = true;
        } else if (a == "--quiet" && !has_eq) {
            o->quiet = true;
        } else {
            *err = "argumento desconhecido: " + std::string(argv[i]);
            return false;
        }
    }
    while (o->data_dir.size() > 1 && o->data_dir.back() == '/') o->data_dir.pop_back();
    if (o->package.empty()) o->package = o->data_dir + "/SimCity_App.package";
    if (o->user_data_dir.empty()) {
        const size_t sl = o->data_dir.find_last_of('/');
        o->user_data_dir = (sl == std::string::npos ? std::string(".") : o->data_dir.substr(0, sl)) + "/SimCityUserData";
    }
    while (o->user_data_dir.size() > 1 && o->user_data_dir.back() == '/') o->user_data_dir.pop_back();
    return true;
}

/* ---- progresso (diagnóstico de abort/sinal) ---------------------------------------------------- */
inline char g_progress[512] = "início";
inline const char *g_tool = "sc_headless";

inline void set_progress(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
inline void set_progress(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(g_progress, sizeof g_progress, fmt, ap);
    va_end(ap);
}

extern "C" inline void schh_fatal_signal(int sig) {
    char buf[700];
    const int n = std::snprintf(buf, sizeof buf, "\n[%s] sinal %d durante: %s\n", g_tool, sig, g_progress);
    if (n > 0) {
        const ssize_t w = ::write(2, buf, static_cast<size_t>(std::min(n, int(sizeof buf - 1))));
        (void)w;
    }
    std::signal(sig, SIG_DFL);
    std::raise(sig);
}

inline void install_signal_handlers() {
    for (int s : {SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGTRAP, SIGFPE}) {
        struct sigaction sa;
        std::memset(&sa, 0, sizeof sa);
        sa.sa_handler = schh_fatal_signal;
        sigemptyset(&sa.sa_mask);
        sa.sa_flags = SA_RESETHAND | SA_ONSTACK;
        sigaction(s, &sa, nullptr);
    }
}

/* ---- estado + backend --------------------------------------------------------------------------- */
struct State;

struct Backend {
    const char *tool;      /* "sc_headless" / "sc_oracle_headless" */
    const char *arch;      /* "arm64" / "x86_64" */
    bool oracle_mode;      /* ScLoadOptions::oracle_mode */
    const ScOracleOverride *overrides; /* desvios `manual` (só oráculo) */
    uint32_t override_count;
    /* Depois do ScLoader::load: monta as tabelas de dispatch (arm64: geradas; oráculo: thunks). */
    bool (*make_tables)(State &st, ScDispatchTables *out, std::string *err);
    /* Depois de shims + install(): oráculo instala trampolins nos slots e registra o unwind. */
    bool (*after_install)(State &st, std::string *err);
    /* Opcional: diagnóstico do backend em stderr no fim (não entra na saída comparável). */
    void (*report)(State &st);
};

struct State {
    Options opt;
    const Backend *be = nullptr;
    ScShimConfig cfg;
    std::unique_ptr<ScLoader> loader;
    std::unique_ptr<ScRuntime> rt;
    std::unique_ptr<ScVirtualStack> stack;
    ScDispatchTables tables;
    CpuCtx ctx;
    std::vector<std::pair<std::string, std::string>> summary;    /* determinístico */
    std::vector<std::pair<std::string, std::string>> perf;       /* tempos (não determinístico) */
    std::vector<std::array<std::string, 5>> checkpoints;         /* tick, simticks, bytes, sha256, arquivo */
    std::string tmp_dir;

    uint64_t host(uint64_t guest) const { return loader->guest_to_host(guest); }
};

inline std::string fmt(const char *f, ...) __attribute__((format(printf, 1, 2)));
inline std::string fmt(const char *f, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, f);
    std::vsnprintf(buf, sizeof buf, f, ap);
    va_end(ap);
    return buf;
}

inline void log(const State &st, const char *f, ...) __attribute__((format(printf, 2, 3)));
inline void log(const State &st, const char *f, ...) {
    if (st.opt.quiet) return;
    std::fprintf(stderr, "[%s] ", st.be ? st.be->tool : g_tool);
    va_list ap;
    va_start(ap, f);
    std::vfprintf(stderr, f, ap);
    va_end(ap);
    std::fputc('\n', stderr);
}

/* Fato determinístico: stdout + summary. */
inline void fact(State &st, const std::string &key, const std::string &value) {
    std::printf("%s=%s\n", key.c_str(), value.c_str());
    st.summary.emplace_back(key, value);
}

inline void perf(State &st, const std::string &key, double value) {
    st.perf.emplace_back(key, fmt("%.3f", value));
    log(st, "perf %s=%.3f", key.c_str(), value);
}

inline double ms_since(std::chrono::steady_clock::time_point t0) {
    return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
}

[[noreturn]] inline void die(const State &st, const std::string &msg) {
    std::fprintf(stderr, "[%s] ERRO (%s): %s\n", st.be ? st.be->tool : g_tool, g_progress, msg.c_str());
    std::fflush(stderr);
    std::fflush(stdout);
    std::exit(2);
}

/* ---- memória guest (= endereço host; mesmo espaço de endereçamento) ----------------------------- */
template <class T> inline T gload(uint64_t a) {
    T v;
    std::memcpy(&v, reinterpret_cast<const void *>(static_cast<uintptr_t>(a)), sizeof v);
    return v;
}
template <class T> inline void gstore(uint64_t a, T v) {
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(a)), &v, sizeof v);
}
inline void *gptr(uint64_t a) { return reinterpret_cast<void *>(static_cast<uintptr_t>(a)); }

inline uint64_t galloc(const State &st, uint64_t n) {
    const uint64_t p = sc_guest_calloc(1, n ? n : 1);
    if (!p) die(st, fmt("alocador guest falhou (%" PRIu64 " B)", n));
    return p;
}

inline uint64_t gstr(const State &st, const std::string &s) {
    const uint64_t p = galloc(st, s.size() + 1);
    std::memcpy(gptr(p), s.c_str(), s.size() + 1);
    return p;
}

/* UTF-8 → UTF-16LE terminado em 0 (wchar_t guest de 16 bits, -fshort-wchar; boot_analysis.md). */
inline uint64_t gwstr16(const State &st, const std::string &s) {
    std::vector<uint16_t> u;
    for (size_t i = 0; i < s.size();) {
        const auto c = static_cast<uint8_t>(s[i]);
        uint32_t cp = 0xFFFD;
        size_t n = 1;
        if (c < 0x80) cp = c;
        else if ((c >> 5) == 6 && i + 1 < s.size()) cp = (c & 0x1Fu) << 6 | (uint8_t(s[i + 1]) & 0x3Fu), n = 2;
        else if ((c >> 4) == 14 && i + 2 < s.size())
            cp = (c & 0x0Fu) << 12 | (uint8_t(s[i + 1]) & 0x3Fu) << 6 | (uint8_t(s[i + 2]) & 0x3Fu), n = 3;
        else if ((c >> 3) == 30 && i + 3 < s.size())
            cp = (c & 0x07u) << 18 | (uint8_t(s[i + 1]) & 0x3Fu) << 12 | (uint8_t(s[i + 2]) & 0x3Fu) << 6 |
                 (uint8_t(s[i + 3]) & 0x3Fu),
            n = 4;
        i += n;
        if (cp >= 0x10000) {
            cp -= 0x10000;
            u.push_back(uint16_t(0xD800 | (cp >> 10)));
            u.push_back(uint16_t(0xDC00 | (cp & 0x3FF)));
        } else {
            u.push_back(uint16_t(cp));
        }
    }
    u.push_back(0);
    const uint64_t p = galloc(st, u.size() * 2);
    std::memcpy(gptr(p), u.data(), u.size() * 2);
    return p;
}

/* ---- chamadas guest ------------------------------------------------------------------------------ */
/* Chama a função guest em `fn` (endereço host) com argumentos inteiros SysV; o 7º em diante vai para a
 * pilha guest. Devolve rax. Confere o equilíbrio da pilha (D6: o `ret` guest desfaz o push). */
inline uint64_t call(State &st, uint64_t fn, std::initializer_list<uint64_t> args, const char *what) {
    CpuCtx &c = st.ctx;
    uint64_t reg[6] = {0, 0, 0, 0, 0, 0};
    std::vector<uint64_t> stk;
    size_t n = 0;
    for (uint64_t a : args) {
        if (n < 6) reg[n] = a;
        else stk.push_back(a);
        ++n;
    }
    c.rdi = reg[0];
    c.rsi = reg[1];
    c.rdx = reg[2];
    c.rcx = reg[3];
    c.r8 = reg[4];
    c.r9 = reg[5];
    c.rax = 0; /* al = 0 vetores (variádicos) */
    c.rip = fn;
    const uint64_t saved = c.rsp;
    uint64_t sp = (saved - stk.size() * 8) & ~uint64_t(15); /* rsp ≡ 0 (mod 16) antes do `call` */
    for (size_t i = 0; i < stk.size(); ++i) gstore<uint64_t>(sp + 8 * i, stk[i]);
    c.rsp = sp;
    char prev[sizeof g_progress];
    std::memcpy(prev, g_progress, sizeof prev);
    set_progress("%s (guest 0x%" PRIx64 ")", what, fn - st.loader->slide());
    sc_call_guest(&c, fn);
    if (c.rsp != sp)
        die(st, fmt("%s: pilha guest desequilibrada (rsp 0x%" PRIx64 " != 0x%" PRIx64 ")", what, c.rsp, sp));
    c.rsp = saved;
    std::memcpy(g_progress, prev, sizeof prev);
    return c.rax;
}

inline uint64_t call_guest_addr(State &st, uint64_t guest_fn, std::initializer_list<uint64_t> args, const char *what) {
    return call(st, st.host(guest_fn), args, what);
}

/* Chamada virtual: fn = (*(obj))[off/8]; obj vai em rdi. */
inline uint64_t vcall(State &st, uint64_t obj, uint64_t off, std::initializer_list<uint64_t> args, const char *what) {
    if (!obj) die(st, fmt("%s: objeto nulo", what));
    const uint64_t vptr = gload<uint64_t>(obj);
    const uint64_t fn = gload<uint64_t>(vptr + off);
    const bool in_text = fn >= st.loader->text_base_host() && fn < st.loader->text_end_host();
    const bool in_imp = fn >= st.loader->import_region_host() && fn < st.loader->import_region_end_host();
    if (!in_text && !in_imp)
        die(st, fmt("%s: vt+0x%" PRIx64 " = 0x%" PRIx64 " fora de __text/imports (vptr 0x%" PRIx64 ")", what, off, fn, vptr));
    std::vector<uint64_t> all;
    all.push_back(obj);
    all.insert(all.end(), args.begin(), args.end());
    /* initializer_list não se monta em runtime: até 7 argumentos (o máximo usado aqui). */
    uint64_t a[8] = {0, 0, 0, 0, 0, 0, 0, 0};
    if (all.size() > 8) die(st, fmt("%s: argumentos demais", what));
    for (size_t i = 0; i < all.size(); ++i) a[i] = all[i];
    switch (all.size()) {
    case 1: return call(st, fn, {a[0]}, what);
    case 2: return call(st, fn, {a[0], a[1]}, what);
    case 3: return call(st, fn, {a[0], a[1], a[2]}, what);
    case 4: return call(st, fn, {a[0], a[1], a[2], a[3]}, what);
    case 5: return call(st, fn, {a[0], a[1], a[2], a[3], a[4]}, what);
    case 6: return call(st, fn, {a[0], a[1], a[2], a[3], a[4], a[5]}, what);
    case 7: return call(st, fn, {a[0], a[1], a[2], a[3], a[4], a[5], a[6]}, what);
    default: return call(st, fn, {a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]}, what);
    }
}

/* Confere que o endereço é início de função esperado: prólogo `push rbp; mov rbp, rsp` (55 48 89 E5)
 * ou, no oráculo, o desvio `manual` (48 B8 imm64 FF E0). Pega binário/fixups de outra versão. */
inline void check_entry(const State &st, uint64_t guest, const char *name) {
    const uint64_t h = st.loader->guest_to_host(guest);
    if (h < st.loader->text_base_host() || h >= st.loader->text_end_host())
        die(st, fmt("%s (0x%" PRIx64 ") fora de __text", name, guest));
    uint8_t b[4];
    std::memcpy(b, gptr(h), 4);
    const bool prologue = b[0] == 0x55 && b[1] == 0x48 && b[2] == 0x89 && b[3] == 0xE5;
    const bool patched = b[0] == 0x48 && b[1] == 0xB8;
    if (!prologue && !(patched && st.be->oracle_mode))
        die(st, fmt("%s (0x%" PRIx64 "): bytes %02x %02x %02x %02x não são prólogo de função — SimCitysub de outra versão?",
                    name, guest, b[0], b[1], b[2], b[3]));
}

/* ---- arquivos ----------------------------------------------------------------------------------- */
inline bool file_sha256(const std::string &path, std::string *hex, uint64_t *size) {
    FILE *f = std::fopen(path.c_str(), "rb");
    if (!f) return false;
    Sha256 h;
    std::vector<uint8_t> buf(1 << 20);
    uint64_t total = 0;
    for (;;) {
        const size_t n = std::fread(buf.data(), 1, buf.size(), f);
        if (!n) break;
        h.update(buf.data(), n);
        total += n;
    }
    const bool ok = !std::ferror(f);
    std::fclose(f);
    *hex = h.hex();
    *size = total;
    return ok;
}

inline bool ensure_dir(const std::string &d) {
    if (d.empty()) return false;
    std::string cur;
    for (size_t i = 0; i <= d.size(); ++i) {
        if (i == d.size() || d[i] == '/') {
            if (!cur.empty()) {
                struct stat sb;
                if (::stat(cur.c_str(), &sb) != 0 && ::mkdir(cur.c_str(), 0755) != 0 && errno != EEXIST) return false;
            }
        }
        if (i < d.size()) cur.push_back(d[i]);
    }
    return true;
}

/* Diretório dos checkpoints: --out-dir, ou um temporário (apagado no fim). */
inline std::string checkpoint_dir(State &st) {
    if (!st.opt.out_dir.empty()) return st.opt.out_dir;
    if (st.tmp_dir.empty()) {
        char tmpl[] = "/tmp/sc_headless.XXXXXX";
        if (!::mkdtemp(tmpl)) die(st, "mkdtemp falhou");
        st.tmp_dir = tmpl;
    }
    return st.tmp_dir;
}

/* --stage scgame: definidos mais abaixo (embrulho de imports GL/áudio/CGLFlushDrawable antes do install). */
inline void scgame_wrap_imports(State &st);
inline constexpr size_t kScgameStackSize = size_t(64) << 20; /* igual ao sc_simcity (--stack-mb 64) */

/* scgame no oráculo (x86_64): setjmp/longjmp NATIVOS. No lado levantado setjmp é intrínseco do lifter
 * (D6) e o import _setjmp aborta (sc_shim_setjmp: "chamado por ponteiro"). No oráculo o código x86
 * ORIGINAL chama _setjmp/_longjmp pela faixa de imports (libpng/libjpeg/FreeType no boot do jogo
 * completo); a ponte sc_oracle_enter não pode retornar a outro quadro (exige ctx->rsp == entrada + 8).
 * Como o nativo roda na pilha guest real e o jmp_buf do jogo É o do Darwin x86_64, os 4 slots passam a
 * pular direto para a libc x86_64 do host (`movabs rax, fn; jmp rax`) — exatamente o que o binário
 * original faz. Só no estágio scgame (dbpf/ecogame não chamam setjmp; o gate fica intocado). */
#if defined(__x86_64__)
extern "C" int _setjmp(int *);
extern "C" void _longjmp(int *, int) __attribute__((noreturn));
inline void scgame_oracle_native_setjmp(State &st) {
    const std::pair<const char *, uint64_t> targets[] = {
        {"_setjmp", reinterpret_cast<uint64_t>(&::_setjmp)},
        {"_longjmp", reinterpret_cast<uint64_t>(&::_longjmp)},
        {"_sigsetjmp", reinterpret_cast<uint64_t>(&::sigsetjmp)},
        {"_siglongjmp", reinterpret_cast<uint64_t>(&::siglongjmp)}};
    const uint64_t lo = st.loader->import_region_host();
    const uint64_t nfunc = std::min<uint64_t>(st.loader->stats().function_imports, st.rt->import_slot_count());
    uint32_t done = 0;
    for (auto [name, fn] : targets) {
        for (uint32_t slot = 0; slot < nfunc; ++slot) {
            if (st.rt->import_slot_name(slot) != name) continue;
            const uint64_t at = lo + 16ull * slot;
            if (st.rt->import_slot_of(at) != int64_t(slot)) die(st, fmt("scgame: slot de %s inconsistente", name));
            const uint64_t page = at & ~uint64_t(16383);
            if (::mprotect(gptr(page), 16384 * 2, PROT_READ | PROT_WRITE) != 0) die(st, "scgame: mprotect(RW) do slot de import");
            uint8_t code[16] = {0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0, 0xCC, 0xCC, 0xCC, 0xCC};
            std::memcpy(code + 2, &fn, 8);
            std::memcpy(gptr(at), code, sizeof code);
            if (::mprotect(gptr(page), 16384 * 2, PROT_READ | PROT_EXEC) != 0) die(st, "scgame: mprotect(RX) do slot de import");
            ++done;
        }
    }
    log(st, "scgame.oracle_native_setjmp=%s", fmt("%u/4 slots (_setjmp/_longjmp/_sigsetjmp/_siglongjmp → libc x86_64 do host)", done).c_str());
}
#endif

/* ---- setup: imagem + 889 imports + shims + alocador guest + 374 __mod_init_func ----------------- */
inline void setup(State &st) {
    const Options &o = st.opt;
    auto t0 = std::chrono::steady_clock::now();

    st.cfg.deterministic = o.deterministic;
    st.cfg.arena_hint = o.deterministic ? kArenaHint : 0;
    st.cfg.arena_size = uint64_t(o.arena_mb) << 20;
    st.cfg.cpu_count = 1; /* pré-condição da Fase 3: 1 worker (SP::cJobManager) */
    st.cfg.executable_path = o.exe_path.empty() ? o.bin.c_str() : o.exe_path.c_str();
    st.cfg.quiet = o.quiet;
    /* scgame: o relógio D9 só anda na troca de buffer do jogo (+1/60 s, ver scgame_flush), nunca por
     * leitura — leituras de outras threads guest (carga, Wwise) não perturbam a thread principal
     * (o mesmo regime do sc_simcity --deterministic, --det-clock-step-ns 0). */
    if (o.stage == Stage::Scgame) st.cfg.clock_step_ns = 0;
    std::string err;
    set_progress("sc_shims_init");
    if (!sc_shims_init(st.cfg, &err)) die(st, "sc_shims_init: " + err);

    ScLoadOptions lo;
    lo.binary_path = o.bin.c_str();
    lo.fixups_path = o.fixups.c_str();
    lo.oracle_mode = st.be->oracle_mode;
    lo.mmap_hint = o.deterministic ? kImageHint : 0;
    lo.data_resolver = sc_make_data_resolver(st.cfg);
    lo.overrides = st.be->oracle_mode ? st.be->overrides : nullptr;
    lo.override_count = st.be->oracle_mode ? st.be->override_count : 0;
    set_progress("ScLoader::load(%s, %s)", o.bin.c_str(), o.fixups.c_str());
    st.loader = ScLoader::load(lo, &err);
    if (!st.loader) die(st, "ScLoader::load: " + err);
    const ScLoadStats &ls = st.loader->stats();
    log(st, "imagem em 0x%" PRIx64 " (slide 0x%" PRIx64 "), __text [0x%" PRIx64 ", 0x%" PRIx64 ")", st.loader->base_host(),
        st.loader->slide(), st.loader->text_base_host(), st.loader->text_end_host());
    if (o.deterministic && st.loader->base_host() != kImageHint) die(st, "hint da imagem não honrado (D9)");
    fact(st, "load.imports", fmt("%u (função %u, dado %u)", ls.imports, ls.function_imports, ls.data_imports));
    fact(st, "load.data_imports_resolved", fmt("%u/%u", ls.data_imports_resolved, ls.data_imports));
    fact(st, "load.fixups", fmt("rebases=%u binds=%u lazy=%u weak_ignorados=%u", ls.rebases, ls.binds, ls.lazy_binds,
                               ls.weak_binds_ignored));
    fact(st, "load.init_funcs", fmt("%u", ls.init_funcs));
    if (st.be->oracle_mode) log(st, "load.oracle_overrides=%u", ls.oracle_overrides);

    set_progress("tabelas de dispatch (%s)", st.be->arch);
    if (!st.be->make_tables(st, &st.tables, &err)) die(st, "tabelas de dispatch: " + err);
    set_progress("ScRuntime::create");
    st.rt = ScRuntime::create(st.loader.get(), st.tables, &err);
    if (!st.rt) die(st, err);
    set_progress("sc_register_all_headless_shims");
    if (!sc_register_all_headless_shims(*st.rt, st.cfg, &err)) die(st, "sc_register_all_headless_shims: " + err);
    const std::vector<std::string> missing = sc_shims_unregistered_imports(*st.rt);
    if (!missing.empty()) die(st, fmt("%zu imports de função sem shim (primeiro: %s)", missing.size(), missing[0].c_str()));
    fact(st, "shims.function_imports", fmt("%u/%u", ls.function_imports, ls.function_imports));
    if (o.stage == Stage::Scgame) scgame_wrap_imports(st);
    st.rt->install();
    if (st.be->after_install) {
        set_progress("after_install (%s)", st.be->arch);
        if (!st.be->after_install(st, &err)) die(st, "after_install: " + err);
    }
#if defined(__x86_64__)
    if (o.stage == Stage::Scgame && st.be->oracle_mode) scgame_oracle_native_setjmp(st);
#endif

    set_progress("ScVirtualStack::create");
    st.stack = ScVirtualStack::create(o.stage == Stage::Scgame ? kScgameStackSize : ScVirtualStack::kDefaultSize,
                                      o.deterministic ? kStackHint : 0, &err);
    if (!st.stack) die(st, "pilha guest: " + err);
    st.ctx = CpuCtx{};
    /* Folga de 512 B acima do primeiro quadro: argumentos de pilha de sc_hh_oracle_call_native e
     * leituras de [rsp+8…] nunca passam do fim do mapeamento. */
    st.ctx.rsp = st.stack->top() - 512;
    st.ctx.image_base_host = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(st.loader->base_host()));
    st.ctx.mxcsr = SC_MXCSR_DEFAULT; /* --mxcsr vale a partir dos estágios dbpf/ecogame */
    sc_shims_bind_thread(&st.ctx, st.stack.get());

    /* D3/D7: runtime C++ guest e exceções alocam pelo operator new/delete da imagem. */
    check_entry(st, ga::kOperatorNew, "__Znwm");
    check_entry(st, ga::kOperatorDelete, "__ZdlPv");
    const uint64_t onew = st.host(ga::kOperatorNew), odel = st.host(ga::kOperatorDelete);
    sc_shims_set_guest_operator_new(onew, odel);
    sc_eh_set_guest_allocator(onew, odel);
    perf(st, "setup_ms", ms_since(t0));

    /* 374 __mod_init_func em ordem de seção (D3). */
    t0 = std::chrono::steady_clock::now();
    const uint32_t total = static_cast<uint32_t>(st.loader->init_func_addrs().size());
    uint32_t done = 0;
    st.loader->run_init_funcs([&](uint64_t addr, uint32_t idx) {
        const uint64_t guest = st.loader->host_to_guest(addr);
        set_progress("__mod_init_func #%u/%u guest=0x%" PRIx64 " (image_offset 0x%" PRIx64 "; nome: init_funcs.idx=%u em symbols.sqlite)",
                     idx, total, guest, addr - st.loader->base_host(), idx);
        if (o.verbose) log(st, "%s", g_progress);
        CpuCtx &c = st.ctx;
        c.rax = c.rcx = c.rdx = c.rsi = c.rdi = c.r8 = c.r9 = c.r10 = c.r11 = 0;
        const uint64_t sp = c.rsp;
        c.rip = addr;
        sc_call_guest(&c, addr);
        if (c.rsp != sp) die(st, fmt("__mod_init_func #%u (guest 0x%" PRIx64 "): pilha desequilibrada", idx, guest));
        ++done;
    });
    set_progress("init concluído");
    fact(st, "init.mod_init_funcs", fmt("%u/%u", done, total));
    perf(st, "init_ms", ms_since(t0));
}

/* ---- estágio dbpf --------------------------------------------------------------------------------- */
struct DbpfHostHeader {
    bool ok = false;
    uint32_t major = 0, minor = 0, index_count = 0;
};

inline DbpfHostHeader read_dbpf_header(const std::string &path) {
    DbpfHostHeader h;
    FILE *f = std::fopen(path.c_str(), "rb");
    if (!f) return h;
    uint8_t b[96];
    if (std::fread(b, 1, sizeof b, f) == sizeof b && std::memcmp(b, "DBPF", 4) == 0) {
        std::memcpy(&h.major, b + 4, 4);
        std::memcpy(&h.minor, b + 8, 4);
        std::memcpy(&h.index_count, b + 0x24, 4);
        h.ok = true;
    }
    std::fclose(f);
    return h;
}

inline void stage_dbpf(State &st) {
    const Options &o = st.opt;
    const auto t0 = std::chrono::steady_clock::now();
    set_progress("estágio dbpf");
    const DbpfHostHeader hh = read_dbpf_header(o.package);
    if (!hh.ok) die(st, "não é um .package DBPF legível: " + o.package);
    fact(st, "dbpf.package", o.package.substr(o.package.find_last_of('/') + 1));
    fact(st, "dbpf.header", fmt("DBPF %u.%u, %u entradas no índice", hh.major, hh.minor, hh.index_count));

    check_entry(st, ga::kZoneObjectNew, "ZoneObject::operator new");
    check_entry(st, ga::kDbpfCtor, "DatabasePackedFile::DatabasePackedFile");
    const uint64_t db = call_guest_addr(st, ga::kZoneObjectNew, {ga::kDbpfSize}, "ZoneObject::operator new(0x2E8)");
    if (!db) die(st, "ZoneObject::operator new(0x2E8) devolveu 0");
    call_guest_addr(st, ga::kDbpfCtor, {db, 0, 0}, "DatabasePackedFile(nullptr, nullptr)");
    vcall(st, db, vt::kDbAddRef, {}, "DatabasePackedFile::AddRef");
    if (!(vcall(st, db, vt::kDbInit, {}, "DatabasePackedFile::Init") & 0xFF)) die(st, "DatabasePackedFile::Init falhou");
    vcall(st, db, vt::kDbSetLocation, {gwstr16(st, o.package)}, "DatabasePackedFile::SetLocation");
    if (!(vcall(st, db, vt::kDbOpen, {kAccessRead, kCDDefault, 0}, "DatabasePackedFile::Open(1, 6, false)") & 0xFF))
        die(st, "DatabasePackedFile::Open falhou: " + o.package);

    const uint64_t vec = galloc(st, 32); /* eastl::vector<Key, fixed_compat_allocator> {begin, end, cap} */
    const uint64_t nkeys = vcall(st, db, vt::kDbGetKeyList, {vec, 0}, "DatabasePackedFile::GetKeyList(&vec, nullptr)");
    const uint64_t kb = gload<uint64_t>(vec), ke = gload<uint64_t>(vec + 8);
    if (ke < kb || (ke - kb) % 12) die(st, fmt("vetor de chaves inválido [0x%" PRIx64 ", 0x%" PRIx64 ")", kb, ke));
    const uint64_t count = (ke - kb) / 12;
    if (count != nkeys) die(st, fmt("GetKeyList devolveu %" PRIu64 " mas o vetor tem %" PRIu64, nkeys, count));
    Sha256 hkeys;
    if (count) hkeys.update(gptr(kb), size_t(count * 12));
    fact(st, "dbpf.keys", fmt("%" PRIu64, count));
    fact(st, "dbpf.keys_sha256", hkeys.hex());

    FILE *tsv = nullptr;
    if (!o.out_dir.empty()) {
        if (!ensure_dir(o.out_dir)) die(st, "não consegui criar " + o.out_dir);
        tsv = std::fopen((o.out_dir + "/dbpf_records.tsv").c_str(), "w");
        if (tsv) std::fprintf(tsv, "idx\tinstance\ttype\tgroup\tsize\tsha256\n");
    }
    const uint64_t limit = o.max_records ? std::min<uint64_t>(o.max_records, count) : count;
    const uint64_t recpp = galloc(st, 8);
    const uint64_t buf = galloc(st, kReadChunk);
    Sha256 hall;
    uint64_t bytes = 0, failed = 0;
    for (uint64_t i = 0; i < limit; ++i) {
        const uint64_t key = kb + 12 * i;
        const uint32_t inst = gload<uint32_t>(key), type = gload<uint32_t>(key + 4), group = gload<uint32_t>(key + 8);
        set_progress("dbpf registro %" PRIu64 "/%" PRIu64 " (%08x!%08x.%08x)", i, limit, group, inst, type);
        gstore<uint64_t>(recpp, 0);
        const uint64_t ok = vcall(st, db, vt::kDbOpenRecord, {key, recpp, kAccessRead, kCDDefault, 1, 0},
                                  "DatabasePackedFile::OpenRecord");
        const uint64_t rec = gload<uint64_t>(recpp);
        if (!(ok & 0xFF) || !rec) {
            ++failed;
            hall.update(gptr(key), 12);
            hall.update_u64(~uint64_t(0));
            if (tsv) std::fprintf(tsv, "%" PRIu64 "\t%08x\t%08x\t%08x\t-1\t-\n", i, inst, type, group);
            continue;
        }
        const uint64_t stream = vcall(st, rec, vt::kRecGetStream, {}, "Record::GetStream");
        const uint64_t size = vcall(st, stream, vt::kStGetSize, {}, "IStream::GetSize");
        Sha256 hrec;
        hall.update(gptr(key), 12);
        hall.update_u64(size);
        for (uint64_t done = 0; done < size;) {
            const uint64_t want = std::min(kReadChunk, size - done);
            const uint64_t got = vcall(st, stream, vt::kStRead, {buf, want}, "IStream::Read");
            if (got != want)
                die(st, fmt("registro %" PRIu64 ": Read devolveu %" PRIu64 " de %" PRIu64 " (offset %" PRIu64 ")", i, got, want, done));
            hrec.update(gptr(buf), size_t(got));
            hall.update(gptr(buf), size_t(got));
            done += got;
        }
        bytes += size;
        vcall(st, db, vt::kDbCloseRecord, {rec}, "DatabasePackedFile::CloseRecord");
        if (tsv) std::fprintf(tsv, "%" PRIu64 "\t%08x\t%08x\t%08x\t%" PRIu64 "\t%s\n", i, inst, type, group, size, hrec.hex().c_str());
    }
    if (tsv) std::fclose(tsv);
    sc_guest_free(buf);
    set_progress("dbpf: fechando");
    vcall(st, db, vt::kDbClose, {}, "DatabasePackedFile::Close");
    vcall(st, db, vt::kDbRelease, {}, "DatabasePackedFile::Release");
    fact(st, "dbpf.records_read", fmt("%" PRIu64 "/%" PRIu64 " (falhas %" PRIu64 ")", limit - failed, limit, failed));
    fact(st, "dbpf.bytes", fmt("%" PRIu64, bytes));
    fact(st, "dbpf.data_sha256", hall.hex());
    perf(st, "dbpf_ms", ms_since(t0));
}

/* ---- estágio ecogame ------------------------------------------------------------------------------ */
/* FileStream guest (operator new(0xB8) + FileStream(char const*) + AddRef + Open). 0 se Open falhar. */
inline uint64_t open_filestream(State &st, const std::string &path, uint64_t access, uint64_t cd, uint64_t share) {
    const uint64_t fs = call_guest_addr(st, ga::kOperatorNewDbg, {ga::kFileStreamSize, 0, 0, 0, 0, 0}, "operator new(0xB8)");
    if (!fs) die(st, "operator new(0xB8) devolveu 0");
    call_guest_addr(st, ga::kFileStreamCtor, {fs, gstr(st, path)}, "FileStream::FileStream(char const*)");
    vcall(st, fs, vt::kStAddRef, {}, "FileStream::AddRef");
    if (!(vcall(st, fs, vt::kFsOpen, {access, cd, share, 0}, "FileStream::Open") & 0xFF)) {
        vcall(st, fs, vt::kStRelease, {}, "FileStream::Release");
        return 0;
    }
    return fs;
}

inline void close_filestream(State &st, uint64_t fs) {
    vcall(st, fs, vt::kStClose, {}, "FileStream::Close");
    vcall(st, fs, vt::kStRelease, {}, "FileStream::Release");
}

/* Save serializado pelo próprio jogo: cEcoGame::WriteInternal (SaveGame/SaveGameChunked são stubs). */
inline void checkpoint(State &st, uint64_t game, uint32_t tick) {
    const uint32_t simticks = static_cast<uint32_t>(vcall(st, game, vt::kEgSimTicks, {}, "cEcoGame::SimTicks"));
    const std::string dir = checkpoint_dir(st);
    const std::string &pfx = st.opt.checkpoint_prefix;
    tick += st.opt.tick_offset; /* rótulo absoluto (C4) */
    const std::string path = dir + "/" + pfx + fmt("_%06u.egb", tick);
    set_progress("checkpoint tick %u → %s", tick, path.c_str());
    const uint64_t fs = open_filestream(st, path, kAccessWrite, kCDCreateAlways, kShareRead);
    if (!fs) die(st, "FileStream::Open(escrita) falhou: " + path);
    const uint64_t ok = call_guest_addr(st, ga::kEcoGameWriteInternal, {game, fs}, "cEcoGame::WriteInternal");
    vcall(st, fs, vt::kStFlush, {}, "FileStream::Flush");
    close_filestream(st, fs);
    if (!(ok & 0xFF)) die(st, fmt("cEcoGame::WriteInternal falhou no tick %u", tick));
    std::string hex;
    uint64_t size = 0;
    if (!file_sha256(path, &hex, &size)) die(st, "não consegui ler " + path);
    st.checkpoints.push_back({fmt("%u", tick), fmt("%u", simticks), fmt("%" PRIu64, size), hex,
                              st.opt.out_dir.empty() ? std::string("-") : path});
    fact(st, pfx + fmt(".%06u", tick), fmt("simticks=%u bytes=%" PRIu64 " sha256=%s", simticks, size, hex.c_str()));
    if (st.opt.out_dir.empty()) ::unlink(path.c_str());
    if (st.opt.deterministic) log(st, "%s clock_ns=%" PRIu64, (pfx + fmt(".%06u", tick)).c_str(), sc_shims_det_clock_peek());
}

/* ---- C2: ações determinísticas sobre a API de unidades do GB::cEcoGame (--script-actions) ------- */
inline constexpr uint32_t kScriptTicks[] = {50, 150, 300, 500};

struct ScriptState {
    uint64_t xform = 0, ref = 0;       /* buffers guest (cSPTransform, cSlotRef) */
    std::vector<uint64_t> created_refs; /* cSlotRef (8 B) das unidades criadas, em ordem */
    uint32_t actions = 0, created = 0, destroyed = 0, ref_checks = 0;
};

inline void script_setup(State &st, uint64_t game, ScriptState &ss) {
    for (auto [a, n] : std::initializer_list<std::pair<uint64_t, const char *>>{
             {ga::kEgCreateUnitIdx, "cEcoGame::CreateUnit(int)"},
             {ga::kEgDestroyUnitRef, "cEcoGame::DestroyUnit(cSlotRef const&)"},
             {ga::kEgRefFromUnitSlot, "cEcoGame::RefFromUnitSlot"},
             {ga::kEgSlotFromUnitRef, "cEcoGame::SlotFromUnitRef"},
             {ga::kEgUnitIsValid, "cEcoGame::UnitIsValid"},
             {ga::kEgUnitFromSlot, "cEcoGame::UnitFromSlot"}})
        check_entry(st, a, n);
    /* as chamadas virtuais usadas são as mesmas já provadas no sc_diff_fn (slots 30/31/34) */
    const uint64_t vptr = gload<uint64_t>(game);
    for (auto [off, fn, n] : std::initializer_list<std::tuple<uint64_t, uint64_t, const char *>>{
             {vt::kEgCreateUnitId, ga::kEgCreateUnitId, "CreateUnit(unsigned)"},
             {vt::kEgDestroyUnitRef, ga::kEgDestroyUnitRef, "DestroyUnit(cSlotRef const&)"},
             {vt::kEgRefFromUnitSlot, ga::kEgRefFromUnitSlot, "RefFromUnitSlot"}})
        if (gload<uint64_t>(vptr + off) != st.host(fn))
            die(st, fmt("vtable de cEcoGame: vt+0x%" PRIx64 " não é %s (0x%" PRIx64 ")", off, n, fn));
    ss.xform = galloc(st, 0x40);
    ss.ref = galloc(st, 16);
    fact(st, "script.enabled", fmt("ticks=50,150,300,500 vt: CreateUnit=0x%" PRIx64 " DestroyUnit=0x%" PRIx64 " RefFromUnitSlot=0x%" PRIx64,
                                   vt::kEgCreateUnitId, vt::kEgDestroyUnitRef, vt::kEgRefFromUnitSlot));
}

/* Uma rodada de ações no tick absoluto `tick`. Tudo é escolhido a partir do estado do jogo (slots
 * válidos em ordem), então os dois lados (arm64 e oráculo) fazem exatamente as mesmas chamadas; o
 * resultado de cada chamada entra nos fatos determinísticos (comparados linha a linha). */
inline void script_actions(State &st, uint64_t game, uint32_t tick, ScriptState &ss) {
    set_progress("script-actions tick %u", tick);
    const uint32_t nslots = uint32_t(vcall(st, game, vt::kEgNumUnitSlots, {}, "cEcoGame::NumUnitSlots"));
    std::vector<uint32_t> valid;
    for (uint32_t i = 0; i < nslots; ++i)
        if (call_guest_addr(st, ga::kEgUnitIsValid, {game, i}, "cEcoGame::UnitIsValid") & 0xFF) valid.push_back(i);
    const size_t nv = valid.size();
    std::string out = fmt("slots=%u valid=%zu", nslots, nv);
    if (nv == 0) {
        fact(st, fmt("script.%06u", tick), out + " (sem unidades: nada a fazer)");
        return;
    }
    /* 1. consultas: RefFromUnitSlot (virtual) → SlotFromUnitRef tem de devolver o mesmo slot */
    uint32_t ok = 0, nq = 0;
    uint64_t refmix = 0;
    for (size_t j = 0; j < 8 && j < nv; ++j) {
        const uint32_t s = valid[(j * nv) / 8];
        const uint64_t r = vcall(st, game, vt::kEgRefFromUnitSlot, {s}, "cEcoGame::RefFromUnitSlot");
        gstore<uint64_t>(ss.ref, r);
        const int32_t back = int32_t(call_guest_addr(st, ga::kEgSlotFromUnitRef, {game, ss.ref}, "cEcoGame::SlotFromUnitRef"));
        ok += back == int32_t(s) ? 1 : 0;
        ++nq;
        refmix = refmix * 0x100000001B3ull ^ r;
    }
    ss.ref_checks += nq;
    out += fmt(" refs_ok=%u/%u refmix=%016" PRIx64, ok, nq, refmix);
    /* 2. CreateUnit(tipo, transform) copiando tipo e transform de 3 unidades existentes */
    out += " create=[";
    for (uint32_t j = 0; j < 3; ++j) {
        const uint32_t s = valid[(size_t(ss.actions) * 7919u + j * (nv / 3 + 1)) % nv];
        const uint64_t unit = call_guest_addr(st, ga::kEgUnitFromSlot, {game, s}, "cEcoGame::UnitFromSlot");
        if (!unit) die(st, fmt("UnitFromSlot(%u) devolveu 0 para slot válido", s));
        const int32_t type = gload<int32_t>(unit + ga::kEcoUnitTypeOff);
        std::memcpy(gptr(ss.xform), gptr(unit + ga::kEcoUnitTransformOff), ga::kSPTransformSize);
        const int32_t slot = int32_t(call_guest_addr(st, ga::kEgCreateUnitIdx, {game, uint32_t(type), ss.xform, 0},
                                                     "cEcoGame::CreateUnit(int, cSPTransform const&, unsigned)"));
        out += fmt("%s%u:t%d→%d", j ? "," : "", s, type, slot);
        if (slot >= 0) {
            ++ss.created;
            ss.created_refs.push_back(vcall(st, game, vt::kEgRefFromUnitSlot, {uint32_t(slot)}, "cEcoGame::RefFromUnitSlot"));
        }
    }
    out += "]";
    /* 3. DestroyUnit(cSlotRef const&) (virtual): a criada mais antiga ainda viva + 1 unidade original */
    out += " destroy=[";
    std::vector<uint64_t> victims;
    if (!ss.created_refs.empty()) {
        victims.push_back(ss.created_refs.front());
        ss.created_refs.erase(ss.created_refs.begin());
    }
    const uint32_t orig = valid[(size_t(ss.actions) * 104729u + nv / 2) % nv];
    victims.push_back(vcall(st, game, vt::kEgRefFromUnitSlot, {orig}, "cEcoGame::RefFromUnitSlot"));
    for (size_t k = 0; k < victims.size(); ++k) {
        gstore<uint64_t>(ss.ref, victims[k]);
        const int32_t s = int32_t(call_guest_addr(st, ga::kEgSlotFromUnitRef, {game, ss.ref}, "cEcoGame::SlotFromUnitRef"));
        vcall(st, game, vt::kEgDestroyUnitRef, {ss.ref}, "cEcoGame::DestroyUnit(cSlotRef const&)");
        const bool still = s >= 0 && (call_guest_addr(st, ga::kEgUnitIsValid, {game, uint32_t(s)}, "cEcoGame::UnitIsValid") & 0xFF);
        out += fmt("%s%d%s", k ? "," : "", s, still ? ":vivo" : ":ok");
        ++ss.destroyed;
    }
    out += "]";
    out += fmt(" valid_after=%u", uint32_t(vcall(st, game, vt::kEgNumValidUnitSlots, {}, "cEcoGame::NumValidUnitSlots")));
    ++ss.actions;
    fact(st, fmt("script.%06u", tick), out);
}

inline void stage_ecogame(State &st) {
    const Options &o = st.opt;
    auto t0 = std::chrono::steady_clock::now();
    set_progress("estágio ecogame");
    for (auto [a, n] : std::initializer_list<std::pair<uint64_t, const char *>>{
             {ga::kSpInitIDSystem, "SP::InitIDSystem"},
             {ga::kResManCtor, "ResourceMan::Manager::Manager"},
             {ga::kSpRegisterDirectory, "SP::RegisterDirectory"},
             {ga::kSpCreatePropertyManager, "SP::CreatePropertyManager"},
             {ga::kSpCreateJobManager, "SP::CreateJobManager"},
             {ga::kMsgServerCtor, "EA::Messaging::Server::Server"},
             {ga::kAsyncRmCtor, "SP::cAsyncResourceManager::cAsyncResourceManager"},
             {ga::kSpCreateGarbageMan, "SP::CreateGarbageMan"},
             {ga::kSpInitCacheSystem, "SP::InitCacheSystem"},
             {ga::kSpSetupResources, "SP::SetupResources"},
             {ga::kGbRegisterRulesResourceFactory, "GB::RegisterRulesResourceFactory"},
             {ga::kGbInitGameVersions, "GB::InitGameVersions"},
             {ga::kGbCreateEcoGame, "GB::CreateEcoGame"},
             {ga::kEcoGameWriteInternal, "GB::cEcoGame::WriteInternal"},
             {ga::kFileStreamCtor, "EA::IO::FileStream::FileStream"}})
        check_entry(st, a, n);

    /* Passos de SP::cAppSystem::PreInit 0x10086c7a0, na ordem (sem diretórios/linha de comando/Trace/UI). */
    /* 1. thread principal e propriedades da aplicação */
    const uint64_t tid = call_guest_addr(st, ga::kThreadGetThreadId, {}, "EA::Thread::GetThreadId");
    call_guest_addr(st, ga::kSpSetMainThreadId, {tid}, "SP::SetMainThreadId");
    call_guest_addr(st, ga::kSpSetAppProperties, {st.host(ga::kAppPropertiesObj)}, "SP::SetAppProperties(&sAppProperties)");
    /* 2. tradutores de chave, coletor, callbacks */
    call_guest_addr(st, ga::kSpInitIDSystem, {}, "SP::InitIDSystem");
    const uint64_t gm = call_guest_addr(st, ga::kSpCreateGarbageMan, {}, "SP::CreateGarbageMan");
    if (!gm) die(st, "SP::CreateGarbageMan devolveu 0");
    call_guest_addr(st, ga::kSpSetGarbageMan, {gm}, "SP::SetGarbageMan");
    call_guest_addr(st, ga::kCallbackSystemInit, {}, "EA::CallbackSystem::Init");
    /* 3. jobs com 1 worker: com 1 CPU o PreInit calcula máscara (1 << max(1, cpus-1)) - 1 = 1 e
     *    sMultiCore = false (pré-condição da Fase 3) */
    const uint64_t jm = call_guest_addr(st, ga::kSpCreateJobManager, {}, "SP::CreateJobManager");
    if (!jm) die(st, "SP::CreateJobManager devolveu 0");
    gstore<uint8_t>(st.host(ga::kSpinWaitMultiCore), 0);
    vcall(st, jm, vt::kJobInit, {1, st.host(ga::kInitBackgroundThreadEnv)}, "cJobManager::Init(1, InitBackgroundThreadEnvironment)");
    call_guest_addr(st, ga::kSpSetJobManager, {jm}, "SP::SetJobManager");
    fact(st, "ecogame.job_workers", "1");
    /* 4. servidor de mensagens (SP::MessageServer() é usado por AddPackageIfValid) */
    const uint64_t ms = call_guest_addr(st, ga::kOperatorNewDbg, {ga::kMsgServerSize, 0, 0, 0, 0, 0}, "operator new(0x128)");
    if (!ms) die(st, "operator new(0x128) devolveu 0");
    call_guest_addr(st, ga::kMsgServerCtor, {ms}, "EA::Messaging::Server::Server");
    vcall(st, ms, vt::kComAddRef, {}, "Messaging::Server::AddRef");
    vcall(st, ms, vt::kMsgSetup, {4, 0}, "Messaging::Server vt+0x28(4, 0)");
    call_guest_addr(st, ga::kMessagingSetServer, {ms}, "EA::Messaging::SetServer");
    call_guest_addr(st, ga::kSpSetMessageServer, {ms}, "SP::SetMessageServer");
    /* 5. EA::ResourceMan::Manager */
    const uint64_t rm = call_guest_addr(st, ga::kZoneObjectNewDbg, {ga::kResManSize, 0, 0, 0, 0, 0}, "ZoneObject::operator new(0x230)");
    if (!rm) die(st, "ZoneObject::operator new(0x230) devolveu 0");
    call_guest_addr(st, ga::kResManCtor, {rm, 0}, "ResourceMan::Manager::Manager(nullptr)");
    vcall(st, rm, vt::kComAddRef, {}, "ResourceMan::Manager::AddRef");
    call_guest_addr(st, ga::kResManSetManager, {rm}, "EA::ResourceMan::SetManager");
    call_guest_addr(st, ga::kSpSetResourceManager, {rm}, "SP::SetResourceManager");
    /* 6. carregador assíncrono de recursos */
    const uint64_t arm = call_guest_addr(st, ga::kOperatorNewDbg, {ga::kAsyncRmSize, 0, 0, 0, 0, 0}, "operator new(0xEF0)");
    if (!arm) die(st, "operator new(0xEF0) devolveu 0");
    call_guest_addr(st, ga::kAsyncRmCtor, {arm}, "SP::cAsyncResourceManager::cAsyncResourceManager");
    vcall(st, arm, vt::kAsyncAddRef, {}, "cAsyncResourceManager::AddRef");
    call_guest_addr(st, ga::kResManSetAsync, {arm}, "EA::ResourceMan::SetAsync");
    call_guest_addr(st, ga::kSpSetAsyncResourceManager, {arm}, "SP::SetAsyncResourceManager");
    /* 6b. caches de recursos (PreInit 10086d730, logo depois do Trace::Server): sem isso (anon)::sRegistry
     *     fica nulo e SP::FlushAllCaches (chamado por GB::InitGameVersions) desreferencia nulo */
    call_guest_addr(st, ga::kSpInitCacheSystem, {rm}, "SP::InitCacheSystem(rm)");
    /* 7. diretório de dados (SP::GetDataDir, id 0xa02149), com separador final */
    const std::string data_dir = o.data_dir + "/";
    const uint64_t wdata = gwstr16(st, data_dir);
    call_guest_addr(st, ga::kSpRegisterDirectory, {ga::kDirIdData, wdata}, "SP::RegisterDirectory(0xa02149)");
    /*    usuário (0xa02151): no app é <bundle>/Resources/SimCityUserData/ (cSimCityApp::Init sem -devDirs);
     *    aqui um diretório de rascunho, vazio e igual nos dois lados (D9), para nada ser gravado no bundle. */
    {
        const std::string user = checkpoint_dir(st) + "/user/";
        if (!ensure_dir(user)) die(st, "não consegui criar " + user);
        call_guest_addr(st, ga::kSpRegisterDirectory, {ga::kDirIdUser, gwstr16(st, user)}, "SP::RegisterDirectory(0xa02151)");
    }
    /*    EcoGame (0x8f03c82) = <SimCityUserData>/EcoGame/, exatamente o que cEcoGame::Init montaria sobre o
     *    diretório de usuário do app: os 82 *-Scripts_*.package que GB::InitGameVersions registra (B7).
     *    Só leitura (root:wheel 0644 no bundle). 0x8f03c83 (override) fica sem registro: no binário só há leituras dele. */
    const std::string ecogame_dir = o.user_data_dir + "/EcoGame/";
    {
        struct stat sb;
        if (::stat(ecogame_dir.c_str(), &sb) != 0 || !S_ISDIR(sb.st_mode))
            die(st, "diretório EcoGame ausente: " + ecogame_dir + " (use --user-data-dir)");
        call_guest_addr(st, ga::kSpRegisterDirectory, {ga::kDirIdEcoGame, gwstr16(st, ecogame_dir)}, "SP::RegisterDirectory(0x8f03c82)");
    }
    /* 8. pacotes de SimCityData (passa por SP::GetSystemInfo → ObjC: boot_analysis.md §4) */
    if (!o.skip_setup_resources) {
        call_guest_addr(st, ga::kSpSetupResources, {wdata, 0, 0}, "SP::SetupResources(data-dir, 0, 0)");
        fact(st, "ecogame.setup_resources", "ok");
    } else {
        fact(st, "ecogame.setup_resources", "pulado");
    }
    /* 9. SP::cAppSystem::Init: gerador de IDs, propriedades embutidas e gerente de propriedades
     *    (cPropertyManager+0x28 = banco usado por GetPropertyListIDs; vem de Init()) */
    const uint64_t idg = call_guest_addr(st, ga::kOperatorNewDbg, {ga::kIdGeneratorSize, 0, 0, 0, 0, 0}, "operator new(0x70)");
    if (!idg) die(st, "operator new(0x70) devolveu 0");
    call_guest_addr(st, ga::kIdGeneratorCtor, {idg}, "SP::cIDGenerator::cIDGenerator");
    call_guest_addr(st, ga::kSpSetIDGenerator, {idg}, "SP::SetIDGenerator");
    call_guest_addr(st, ga::kSpApplyBuiltInPropertySettings, {}, "SP::ApplyBuiltInPropertySettings");
    const uint64_t pm = call_guest_addr(st, ga::kSpCreatePropertyManager, {}, "SP::CreatePropertyManager");
    if (!pm) die(st, "SP::CreatePropertyManager devolveu 0");
    vcall(st, pm, vt::kComAddRef, {}, "cPropertyManager::AddRef");
    call_guest_addr(st, ga::kSpSetPropertyManager, {pm}, "SP::SetPropertyManager");
    vcall(st, pm, vt::kPmSetDevMode, {0}, "cPropertyManager::SetDevMode(false)");
    vcall(st, pm, vt::kPmInit, {}, "cPropertyManager::Init");
    /* 10–11. regras GlassBox e versões dos scripts */
    call_guest_addr(st, ga::kGbRegisterRulesResourceFactory, {1, 1}, "GB::RegisterRulesResourceFactory(true, true)");
    call_guest_addr(st, ga::kGbInitGameVersions, {0}, "GB::InitGameVersions(nullptr)");
    /* (anon)::sGameToVersionInfoMap = 2 eastl::hash_map (40 B cada; nº de elementos em +0x14), um por
     * grupo kEcosystemGroup + {0, 1} (jogo base / DLC). */
    fact(st, "ecogame.game_versions",
         fmt("base=%u dlc=%u", gload<uint32_t>(st.host(ga::kGameToVersionInfoMap) + 0x14),
             gload<uint32_t>(st.host(ga::kGameToVersionInfoMap) + 40 + 0x14)));
    /* 12. jogo (caminho de SC::cTerrainRegion::LoadRegionGame) */
    const uint64_t game = call_guest_addr(st, ga::kGbCreateEcoGame, {}, "GB::CreateEcoGame");
    if (!game) die(st, "GB::CreateEcoGame devolveu 0");
    if (!(vcall(st, game, vt::kEgInitCore, {}, "cEcoGame::InitCore") & 0xFF)) die(st, "cEcoGame::InitCore falhou");
    perf(st, "ecogame_boot_ms", ms_since(t0));
    if (o.city.empty()) {
        fact(st, "ecogame.city", "nenhuma (--city ausente: parando depois de InitCore)");
        return;
    }
    /* 13. cidade (.egb gzip ou save chunked; LoadGame decide pelo u32 inicial) */
    t0 = std::chrono::steady_clock::now();
    std::string city_hex;
    uint64_t city_size = 0;
    if (!file_sha256(o.city, &city_hex, &city_size)) die(st, "não consegui ler --city " + o.city);
    fact(st, "ecogame.city", o.city.substr(o.city.find_last_of('/') + 1));
    fact(st, "ecogame.city_sha256", city_hex);
    const uint64_t fs = open_filestream(st, o.city, kAccessRead, kCDDefault, kShareRead);
    if (!fs) die(st, "FileStream::Open(leitura) falhou: " + o.city);
    /* LoadGame(stream, log, callback = nullptr, tEcoLoadDataFilter{0, 0} em r8). `log` recebe o texto de
     * SP::Output (LoadRegionGame passa nullptr); com --out-dir vai para <out-dir>/<tool>_loadgame.log. */
    uint64_t logfs = 0;
    if (!o.out_dir.empty() && ensure_dir(o.out_dir))
        logfs = open_filestream(st, o.out_dir + "/" + st.be->tool + "_loadgame.log", kAccessWrite, kCDCreateAlways, kShareRead);
    const uint64_t loaded = vcall(st, game, vt::kEgLoadGame, {fs, logfs, 0, 0}, "cEcoGame::LoadGame");
    close_filestream(st, fs);
    if (logfs) {
        vcall(st, logfs, vt::kStFlush, {}, "FileStream::Flush");
        close_filestream(st, logfs);
    }
    if (!(loaded & 0xFF)) die(st, "cEcoGame::LoadGame falhou");
    fact(st, "ecogame.loaded.simticks", fmt("%u", uint32_t(vcall(st, game, vt::kEgSimTicks, {}, "cEcoGame::SimTicks"))));
    fact(st, "ecogame.loaded.unit_slots", fmt("%u", uint32_t(vcall(st, game, vt::kEgNumUnitSlots, {}, "cEcoGame::NumUnitSlots"))));
    fact(st, "ecogame.loaded.valid_unit_slots",
         fmt("%u", uint32_t(vcall(st, game, vt::kEgNumValidUnitSlots, {}, "cEcoGame::NumValidUnitSlots"))));
    fact(st, "ecogame.loaded.zone_slots", fmt("%u", uint32_t(vcall(st, game, vt::kEgNumZoneSlots, {}, "cEcoGame::NumZoneSlots"))));
    fact(st, "ecogame.loaded.maps", fmt("%u", uint32_t(vcall(st, game, vt::kEgNumMaps, {}, "cEcoGame::NumMaps"))));
    perf(st, "ecogame_load_ms", ms_since(t0));

    /* 14. ticks com MXCSR do gate (0x1F80 / 0x9F80) e checkpoints a cada K ticks (tick 0 = pós-carga). */
    ScriptState ss;
    if (o.script_actions) script_setup(st, game, ss);
    checkpoint(st, game, 0);
    if (o.clock_at_start && o.deterministic) {
        const uint64_t now = sc_shims_det_clock_peek();
        if (o.clock_at_start > now) sc_shims_det_advance_clock(o.clock_at_start - now);
        log(st, "clock_at_start: %" PRIu64 " → %" PRIu64, now, sc_shims_det_clock_peek());
    }
    /* Tempo só de UpdateBySimTicks (os checkpoints — WriteInternal + gzip + SHA-256 — ficam à parte). */
    double tick_ms = 0, ckpt_ms = 0;
    for (uint32_t t = 1; t <= o.ticks; ++t) {
        set_progress("tick %u/%u", t, o.ticks);
        const auto t1 = std::chrono::steady_clock::now();
        vcall(st, game, vt::kEgUpdateBySimTicks, {1}, "cEcoGame::UpdateBySimTicks(1)");
        tick_ms += ms_since(t1);
        if (o.deterministic) sc_shims_det_advance_clock(kTickClockNs);
        if (o.script_actions)
            for (uint32_t at : kScriptTicks)
                if (t + o.tick_offset == at) script_actions(st, game, at, ss);
        if ((o.checkpoint_every && t % o.checkpoint_every == 0) || t == o.ticks) {
            const auto t2 = std::chrono::steady_clock::now();
            checkpoint(st, game, t);
            ckpt_ms += ms_since(t2);
        }
    }
    fact(st, "ecogame.ticks", fmt("%u", o.ticks));
    if (o.script_actions)
        fact(st, "script.total", fmt("actions=%u created=%u destroyed=%u ref_checks=%u", ss.actions, ss.created, ss.destroyed, ss.ref_checks));
    fact(st, "ecogame.final.simticks", fmt("%u", uint32_t(vcall(st, game, vt::kEgSimTicks, {}, "cEcoGame::SimTicks"))));
    /* MXCSR da thread do tick depois dos N ticks: só os bits de controle (6..15) — as flags de exceção
     * (0..5) são acumuladas pelo hardware no oráculo e não são modeladas no runtime (sc_fp.h). Prova que o
     * modo do gate (0x1F80 / 0x9F80 = FTZ) continuou valendo durante toda a simulação. */
    fact(st, "ecogame.final.mxcsr_control", fmt("0x%04X", st.ctx.mxcsr & 0xFFC0u));
    log(st, "mxcsr final (com flags) = 0x%04X", st.ctx.mxcsr);
    perf(st, "ticks_ms", tick_ms);
    perf(st, "checkpoints_ms", ckpt_ms);
    if (o.ticks) perf(st, "ms_por_tick", tick_ms / o.ticks);
}

/* ---- estágio scgame (C3, auditoria P0-2): o jogo completo, sem janela, nos dois lados ---------------
 * _main(argc, argv) da imagem (EAMain → SC::cSimCityApp::Init/Run/Shutdown) como o sc_simcity faz, mas
 * sobre o Canvas headless de sc_manual (src/manual/sc_manual_sdl3.cpp sem SC_HAVE_SDL3: mesmos eventos
 * de Canvas 0x1ee1004/0x1ee1020/0x1ee100a, laço de frames dentro de Canvas::Tick, dt fixo 1/30 s), os
 * 337 GL no-op e o áudio silencioso dos shims headless — o mesmo código C++ em arm64 (levantado) e em
 * x86_64 (__text original sob Rosetta 2, desvios `manual` = os mesmos overrides). Nada de SDL3.
 *   - bundle-sombra em --scgame-dir (como o sc_simcity): Contents/MacOS/SimCitysub → --bin,
 *     Resources/SimCityData → --data-dir, Resources/SimCityUserData = clone APFS do --user-data-dir,
 *     ApplicationSupport/SimCity/EcoGame semeado com os scripts GlassBox; HOME/TMPDIR dentro dele. O
 *     diretório é RECRIADO a cada rodada (o jogo grava saves/Preferences: estado de rodadas anteriores
 *     mudaria o boot). Os dois lados precisam de caminhos de MESMO comprimento (o comprimento do caminho
 *     da userdata muda o estado — VERIFICATION_FORTRESS_REPORT.md §6).
 *   - D9: relógio +1/60 s por _CGLFlushDrawable do jogo e 0 por leitura; 1 CPU; hints fixos.
 *   - --city <SimCityData/Cities/city_*.egb>: carga offline pelo mesmo caminho do sc_simcity (overlay/
 *     automação de sc_manual: SetOfflineGameState → template/box → CreateGame → ClaimBox →
 *     cGameAppMode::RequestLoadRegionGameOffline) no frame --load-after-frames.
 *   - a cada --checkpoint-every trocas de buffer (e na última): estado da cidade (cGameAppMode::ActiveCity
 *     +0x268, cGameUI +0xd4/+0xd8) e, com a cidade ativa, o GB::cEcoGame DELA serializado pelo próprio
 *     jogo (cEcoGame::WriteInternal, o mesmo do estágio ecogame) + SimTicks/NumUnitSlots; contadores de
 *     chamadas GL/áudio por import (hash + totais). Tudo em fatos determinísticos (comparáveis com diff).
 */
namespace scg {
inline constexpr uint64_t kMain = 0x100005680;          /* _main(int, char**) */
inline constexpr uint64_t kSpApp = 0x10047d730;         /* SP::App() */
inline constexpr uint64_t kGameAppMode = 0x100ca97f0;   /* SC::GameAppMode(SP::cApp*) */
inline constexpr uint64_t kGameUI = 0x1009ae180;        /* SC::GameUI() */
inline constexpr uint64_t kActiveCityOff = 0x268;       /* cGameAppMode: AutoRefCount<GB::cIEcoGame> */
inline constexpr uint64_t kUiLoadingOff = 0xd4, kUiFinalizedOff = 0xd8;
inline constexpr uint64_t kEcoGameVtbl = 0x100f625f0;   /* __ZTVN2GB8cEcoGameE (herança simples: vptr = +0x10) */
inline constexpr uint64_t kFrameNs = 16666667ull;       /* 1/60 s por troca de buffer */
inline constexpr size_t kMaxCounted = 512;
/* carga offline da cidade (mesmos passos de load_city_offline em src/manual/sc_manual_sdl3.cpp) */
inline constexpr uint64_t kLocalSaveManager = 0x10098b0f0, kLocalTemplateManager = 0x100989a60;
inline constexpr uint64_t kVecUintCtor = 0x100010320, kVecUintDtor = 0x10000e450, kGetTemplateIds = 0x100988de0;
inline constexpr uint64_t kTmplCtor = 0x100988e10, kTmplDtor = 0x100988f70, kTmplInit = 0x100988e20, kTmplGetBoxData = 0x1009894d0,
                          kTmplGetBoxUIDs = 0x1009895b0, kTmplGetMetaData = 0x100988eb0;
inline constexpr uint64_t kJsonCtor = 0x1004e4310, kJsonDtor = 0x1004e4320, kJsonIndex = 0x1004e5af0, kJsonAsInt = 0x1004e5030,
                          kStrKey = 0x100e737c4 /* "key" */;
inline constexpr uint64_t kAllocatorCtor = 0x100003170, kStringCtor = 0x10004a130, kStringDtor = 0x100005b30;
inline constexpr uint64_t kNetUIManager = 0x100daad30, kSetOfflineGameState = 0x100dab190;
/* Gameplay script (--gameplay-script): endereços de symbols.sqlite / src/recomp */
inline constexpr uint64_t kLayerVecOff = 0x2150;            /* SC::cLayerManager::mLayers (eastl::vector<cLayer>) */
inline constexpr uint64_t kLayerVecSize = 0x100042ee0;      /* eastl::vector<SC::cLayer>::size() const */
inline constexpr uint64_t kLayerToggle = 0x100c58ee0;       /* SC::cLayerManager::ToggleLayer(int, bool) */
inline constexpr uint64_t kScriptsNumUnits = 0x10043eff0;   /* GB::cEcoGameScripts::NumUnitEntries() const */
inline constexpr uint64_t kScriptsUnitEntry = 0x10043f040;  /* GB::cEcoGameScripts::UnitEntryFromIndex(int) const */
inline constexpr uint64_t kGetPropAsInt = 0x10000a8a0;      /* SP::GetPropertyAsInt(cPropertyList const*, uint32, int*) */
inline constexpr uint32_t kPropDisasterType = 0x0d4ba1a5u;  /* propriedade lida por SC::cDisasterGame::UnitCreate */
inline constexpr uint64_t kUiLayerManagerVt = 0xf8;         /* SC::cGameUI::LayerManager() */
inline constexpr uint64_t kUiGameScriptsVt = 0x70;          /* SC::cGameUI::GameScripts() */
inline constexpr uint64_t kUiSetSelectedUnitVt = 0x1b8;     /* SC::cGameUI::SetSelectedUnit(int) */
inline constexpr uint64_t kUiSetUnitUnderMouseVt = 0x1c0;   /* SC::cGameUI::SetUnitUnderMouse(int) */
inline constexpr uint64_t kUiSetRolloverUnitVt = 0x1d8;     /* SC::cGameUI::SetRolloverUnit(int) */
inline constexpr uint64_t kUiNumToolsVt = 0x240;            /* SC::cGameUI::NumTools() */
inline constexpr uint64_t kUiToolFromIndexVt = 0x248;       /* SC::cGameUI::ToolFromIndex(int) */
inline constexpr uint64_t kUiActivateToolVt = 0x278;        /* SC::cGameUI::UIActivateTool(int) */
inline constexpr uint64_t kUiDeactivateToolVt = 0x280;      /* SC::cGameUI::UIDeactivateTool(bool) */
inline constexpr uint64_t kUiLeftDoubleClickVt = 0x290;     /* SC::cGameUI::OnLeftMouseDoubleClick() */
inline constexpr uint64_t kUiLeftClickVt = 0x298;           /* SC::cGameUI::OnLeftMouseClick() */
inline constexpr uint64_t kUiEscapeKeyVt = 0x2a0;           /* SC::cGameUI::HandleEscapeKey() */
inline constexpr uint64_t kUiSetGameSpeedVt = 0x2a8;        /* SC::cGameUI::SetGameSpeed(SC::tGameSpeed) */
inline constexpr uint64_t kExecZoomCamera = 0x100c8ced0;    /* ExecuteZoomCamera(cIGameUI*, char*) */
inline constexpr uint64_t kExecRotateCamera = 0x100c8ce00;  /* ExecuteRotateCamera(cIGameUI*, char*) */
inline constexpr uint64_t kExecRotateStop = 0x100c8ce70;    /* ExecuteRotateCameraStop(cIGameUI*, char*) */
inline constexpr uint64_t kToolTargetUnitIdxVt = 0x130;     /* SC::cTool::GetTargetUnitEntryIndex() const */
inline constexpr uint64_t kVtblToolTornado = 0x100f87b00;   /* __ZTVN2SC12cToolTornadoE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolUFO = 0x100f87d18;       /* __ZTVN2SC8cToolUFOE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolDisasterPlop = 0x100f8d018; /* __ZTVN2SC17cToolDisasterPlopE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolMonsterTester = 0x100f8d230; /* __ZTVN2SC18cToolMonsterTesterE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolPathPlacer = 0x100f874b8;    /* __ZTVN2SC15cToolPathPlacerE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolMetaLotZone = 0x100f872a0;   /* __ZTVN2SC16cToolMetaLotZoneE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolPlop = 0x100f876d0;          /* __ZTVN2SC9cToolPlopE (+0x10 = vptr) */
inline constexpr uint64_t kVtblToolBulldozer = 0x100f87068;     /* __ZTVN2SC14cToolBulldozerE (+0x10 = vptr) */
inline constexpr uint64_t kSendInputEvent = 0x100231890;        /* (anon)::SendInputEvent(EA::Input::Event*) */
inline constexpr uint64_t kExecRoadDrawType = 0x100c8a960;      /* ExecuteRoadDrawType(SC::cIGameUI*, char*) */
/* Fase D (--gameplay-script debug): ExecuteGameCommand, CheatManager, EditorUI, LocalSaveManager, Region/GreatWorks */
inline constexpr uint64_t kExecGameCommand = 0x100c8b790;       /* bool(cIGameUI*, char* line, const char* cheat, JSValueRef*=0) */
inline constexpr uint64_t kCheatManager = 0x10047d860;          /* SP::CheatManager() */
inline constexpr uint64_t kCmRunCheatVt = 0x48, kCmLastErrorVt = 0x50, kCmGetMatchingVt = 0x60;
inline constexpr uint64_t kUiEditorVt = 0xf0;                   /* SC::cGameUI::Editor() const */
inline constexpr uint64_t kEdActivate = 0x100c34060, kEdDeactivate = 0x100c34690, kEdCanMoveUnit = 0x100c34bd0,
                          kEdIsEditable = 0x100c35730, kEdCanEditUnit = 0x100c357b0, kEdModuleLimit = 0x100c35af0;
inline constexpr uint64_t kLsmVtbl = 0x100f334e0;
inline constexpr uint64_t kLsmGameFromGroupVt = 0x58, kLsmTemplateTypeVt = 0x60, kLsmGameGroupVt = 0x68,
                          kLsmDeleteGameVt = 0x98, kLsmBoxUidGBVt = 0xa0, kLsmSetBoxNameVt = 0xb8,
                          kLsmSetRegionNameVt = 0xc0, kLsmCurGameIdVt = 0xd0, kLsmBoxMetaVt = 0xf8,
                          kLsmSetActiveMetaVt = 0x108, kLsmGetActiveMetaVt = 0x110, kLsmGameListVt = 0x118,
                          kLsmGetGameVt = 0x170, kLsmDirSizeVt = 0x238, kLsmCopyGameVt = 0x288, kLsmSaveAsVt = 0x290;
inline constexpr uint64_t kGameManager = 0x10091fb50, kGmCommitGameVt = 0x50;
inline constexpr uint64_t kJsonReaderCtor = 0x1004de420, kJsonReaderDtor = 0x1004de460, kJsonReaderParse = 0x1004de470;
inline constexpr uint64_t kGamRequestGreatWorks = 0x1009c5c10;  /* SC::cGameAppMode::RequestGreatWorksContributors(u32 reload) */
inline constexpr uint64_t kGamRegionVt = 0xd0, kGamOwnedVt = 0xe0, kGamNumCitiesVt = 0xf0, kGamCityGameVt = 0xf8,
                          kGamCityUidVt = 0x100, kGamLastCityUidVt = 0x108, kGamLastBoxIdVt = 0x110,
                          kGamRegionIdVt = 0x118, kGamActiveCityUidVt = 0x120, kGamActiveCityBoxVt = 0x128,
                          kGamCityIdxFromUidVt = 0x130;
inline constexpr uint64_t kVtblToolRegion = 0x100f878e8;        /* +0x10 = vptr */
inline constexpr uint64_t kTrSetSelected = 0x100b90250, kTrSendZoom = 0x100b90ac0, kTrDeselect = 0x100b90bc0,
                          kTrIdxFromBoxId = 0x100b901f0, kTrUnitsOff = 0xb78, kTrBoxIdsOff = 0xb98,
                          kVecBBoxSize = 0x1004d9920;
/* Fase E (--gameplay-script build/build_det): câmeras WASD/Glide + construção real com commit */
inline constexpr uint64_t kAppCameraMgrVt = 0xe0, kCamMgrActiveIdVt = 0x80, kCamMgrNumVt = 0x98,
                          kCamMgrByIdxVt = 0xa0, kCamMgrSetActiveIdxVt = 0xb0;
inline constexpr uint64_t kVtblWASDCam = 0x100f8aa48;           /* +0x10 = vptr */
inline constexpr uint64_t kWasdSetOrtho = 0x100c88830, kWasdMatchViewer = 0x100c89630;
inline constexpr uint64_t kCamDirector = 0x1009ae1d0, kCamDirUnFollow = 0x100cd34a0,
                          kCamDirRestoreProp = 0x100cd3410, kCamDirIsFollowing = 0x100cd3450;
inline constexpr uint64_t kUiCityGroundVt = 0x218, kUiToolMessageVt = 0x288;
inline constexpr uint64_t kVtblToolSkybridge = 0x100f331e8;     /* +0x10 = vptr */
inline constexpr uint64_t kVtblToolPathSelector = 0x100f329a0;  /* +0x10 = vptr */
inline constexpr uint64_t kSafeGap = 65536; /* oráculo: chamadas guest 64 KiB abaixo do quadro host */

struct GameplayState {
    bool initialized = false;
    uint64_t ready_frame = 0;
    uint32_t num_layers = 0;
    uint32_t num_tools = 0;
    std::vector<int32_t> unique_tool_indices; /* ferramentas selecionadas (1 por classe + extras no modo deep) */
    std::vector<uint64_t> unique_tool_vptrs;  /* vptr correspondente */
    std::vector<std::pair<int32_t, int32_t>> disaster_entries; /* (kind, id_or_idx) */
    size_t layer_cursor = 0;
    int32_t active_layer = -1;
    size_t tool_cursor = 0;
    int32_t active_tool = -1;
    uint32_t tool_substep = 0;
    uint32_t road_draw_mode = 0;
    uint32_t sim_boost_steps = 0;
    size_t disaster_cursor = 0;
    int32_t active_disaster_slot = -1;
    uint64_t active_disaster_frame = 0;
    uint32_t layers_toggled = 0;
    uint32_t tools_exercised = 0;
    uint32_t mouse_events_sent = 0;
    uint32_t extra_simticks = 0;
    uint32_t disasters_spawned = 0;
    uint32_t units_inspected = 0;
    uint32_t camera_ops = 0;
    uint32_t debug_step = 0;
    uint32_t debug_cmds_ok = 0;
    int32_t region_tool_idx = -1;
    uint32_t build_step = 0;
    int32_t saved_cam_idx = -1;
    uint64_t wasd_cam_ptr = 0;
    int32_t ground_x = 640, ground_y = 360;
    std::vector<int32_t> road_tools, zone_tools, plop_tools;
    int32_t doze_tool = -1, path_sel_tool = -1, skybridge_tool = -1;
    uint64_t ev_buf = 0;
    int32_t last_mx = 640, last_my = 360;
};

struct Run {
    State *st = nullptr;
    ScFn real_flush = nullptr;
    uint64_t flushes = 0;
    uint32_t checkpoints = 0, city_checkpoints = 0;
    bool in_checkpoint = false;
    uint64_t foreign_thread_flushes = 0;
    int64_t city_ready_flush = -1;
    bool city_requested = false;
    uint32_t city_box_id = 0;
    std::string city_status = "não pedida";
    pthread_t main_thread{};
    GameplayState gp;
};
inline Run g_run;

/* contadores por import embrulhado (GL + áudio); um ScFn distinto por índice (sem closures no ScFn) */
inline std::array<ScFn, kMaxCounted> g_real{};
inline std::array<std::atomic<uint64_t>, kMaxCounted> g_count{};
inline std::array<std::string, kMaxCounted> g_name{};
inline size_t g_ncounted = 0;
inline std::atomic<uint64_t> g_flush_count{0};

template <size_t I> void counted(CpuCtx *ctx) {
    g_count[I].fetch_add(1, std::memory_order_relaxed);
    g_real[I](ctx);
}
template <size_t... I> constexpr std::array<ScFn, sizeof...(I)> make_counted(std::index_sequence<I...>) { return {{&counted<I>...}}; }
inline constexpr std::array<ScFn, kMaxCounted> kCounted = make_counted(std::make_index_sequence<kMaxCounted>{});

inline bool is_gl(const std::string &n) {
    return (n.size() > 3 && n.compare(0, 3, "_gl") == 0 && n[3] >= 'A' && n[3] <= 'Z') || n.rfind("_CGL", 0) == 0;
}
inline bool is_audio(const std::string &n) {
    for (const char *p : {"_AUGraph", "_NewAUGraph", "_DisposeAUGraph", "_AudioUnit", "_AudioOutputUnit", "_AudioObject", "_AudioDevice"})
        if (n.rfind(p, 0) == 0) return true;
    return false;
}

/* Resumo determinístico dos contadores: total GL, draws, total áudio, SHA-256 de "nome=contagem" (≠ 0). */
inline std::string counters_summary() {
    uint64_t gl = 0, draws = 0, audio = 0, distinct = 0;
    std::vector<std::pair<std::string, uint64_t>> v;
    for (size_t i = 0; i < g_ncounted; ++i) {
        const uint64_t c = g_count[i].load(std::memory_order_relaxed);
        if (!c) continue;
        ++distinct;
        v.emplace_back(g_name[i], c);
        if (is_audio(g_name[i])) audio += c;
        else {
            gl += c;
            if (g_name[i].rfind("_glDraw", 0) == 0) draws += c;
        }
    }
    const uint64_t fl = g_flush_count.load(std::memory_order_relaxed);
    v.emplace_back("_CGLFlushDrawable", fl);
    gl += fl;
    std::sort(v.begin(), v.end());
    Sha256 h;
    for (auto &[n, c] : v) {
        const std::string line = n + "=" + std::to_string(c) + "\n";
        h.update(line.data(), line.size());
    }
    return fmt("gl_calls=%" PRIu64 " gl_draws=%" PRIu64 " audio_calls=%" PRIu64 " imports_hit=%" PRIu64 " counts_sha256=%s", gl, draws,
               audio, distinct + 1, h.hex().substr(0, 16).c_str());
}

/* Carga offline da cidade --city, feita PELO HARNESS (não pela automação do sc_manual): o
 * GuestScope::alloc do sc_manual põe os temporários na pilha guest logo abaixo do rsp do override; no
 * oráculo essa região é o próprio quadro da ponte (sc_oracle_enter guarda o CpuCtx do override ali —
 * 656 B abaixo do endereço de retorno), e os ~0x2c0 B de temporários de load_city_offline sobrescrevem
 * ctx->image_base_host → "dispatch falhou: endereço fora de __text". Aqui os mesmos passos (template/box
 * → CreateGame → ClaimBox → RequestLoadRegionGameOffline), com temporários no heap guest (galloc) e
 * idênticos nos dois lados. Devolve a descrição (fato). */
inline bool parse_box_key(const std::string &path, uint32_t key[3]) {
    const std::string f = path.substr(path.find_last_of('/') + 1);
    unsigned long long n = 0, a = 0, b = 0, c = 0;
    char tail[8] = {0};
    if (std::sscanf(f.c_str(), "city_%llu_%llu_%llu_%llu.%7s", &n, &a, &b, &c, tail) != 5 || std::strcmp(tail, "egb") != 0) return false;
    key[0] = uint32_t(a), key[1] = uint32_t(b), key[2] = uint32_t(c);
    return true;
}

inline std::string load_city(State &st) {
    uint32_t want[3];
    if (!parse_box_key(st.opt.city, want)) return "falhou: não é Cities/city_<n>_<instance>_<type>_<group>.egb";
    const uint64_t app = call_guest_addr(st, kSpApp, {}, "SP::App");
    const uint64_t gam = app ? call_guest_addr(st, kGameAppMode, {app}, "SC::GameAppMode") : 0;
    const uint64_t lsm = call_guest_addr(st, kLocalSaveManager, {}, "GB::LocalSaveManager");
    const uint64_t ltm = call_guest_addr(st, kLocalTemplateManager, {}, "GB::LocalTemplateManager");
    if (!gam || !lsm || !ltm) return "falhou: cGameAppMode/LocalSaveManager/LocalTemplateManager nulos";
    const uint64_t netui = call_guest_addr(st, kNetUIManager, {}, "SC::NetUIManager");
    call_guest_addr(st, kSetOfflineGameState, {netui, 1}, "cNetUIManager::SetOfflineGameState(1)");
    const uint64_t ids = galloc(st, 0x80);
    call_guest_addr(st, kVecUintCtor, {ids}, "eastl::vector<unsigned>::vector");
    if (call_guest_addr(st, kGetTemplateIds, {ltm, ids}, "cLocalTemplateManager::GetTemplateIds") & 0xFFFFFFFF)
        return "falhou: GetTemplateIds";
    const uint64_t ib = gload<uint64_t>(ids), ie = gload<uint64_t>(ids + 8);
    const uint64_t tmpl = galloc(st, 0x100), outn = galloc(st, 16), outkeys = galloc(st, 16), outuids = galloc(st, 16), json = galloc(st, 0x80);
    int32_t template_key = -1, box_uid = 0;
    const size_t ntemplates = size_t((ie - ib) / 4);
    for (size_t i = 0; i < ntemplates && template_key < 0; ++i) {
        const uint32_t tid = gload<uint32_t>(ib + 4 * i);
        call_guest_addr(st, kTmplCtor, {tmpl}, "cLocalGameTemplate::cLocalGameTemplate");
        if ((call_guest_addr(st, kTmplInit, {tmpl, tid}, "cLocalGameTemplate::Init") & 0xFFFFFFFF) == 0 &&
            (call_guest_addr(st, kTmplGetBoxData, {tmpl, outn, outkeys, outuids}, "cLocalGameTemplate::GetBoxData") & 0xFF) == 0) {
            const int32_t n = gload<int32_t>(outn);
            const uint64_t keys = gload<uint64_t>(outkeys), uids = gload<uint64_t>(outuids);
            for (int32_t k = 0; k < n; ++k) {
                const uint64_t kk = keys + 12 * uint64_t(k);
                if (gload<uint32_t>(kk) == want[0] && gload<uint32_t>(kk + 4) == want[1] && gload<uint32_t>(kk + 8) == want[2]) {
                    box_uid = gload<int32_t>(uids + 4 * uint64_t(k));
                    call_guest_addr(st, kJsonCtor, {json, 0}, "Json::Value::Value");
                    if ((call_guest_addr(st, kTmplGetMetaData, {tmpl, json}, "cLocalGameTemplate::GetMetaData") & 0xFFFFFFFF) == 0) {
                        const uint64_t v = call_guest_addr(st, kJsonIndex, {json, st.host(kStrKey)}, "Json::Value::operator[](\"key\")");
                        if (v) template_key = int32_t(call_guest_addr(st, kJsonAsInt, {v}, "Json::Value::asInt"));
                    }
                    call_guest_addr(st, kJsonDtor, {json}, "Json::Value::~Value");
                    break;
                }
            }
        }
        if (template_key < 0) call_guest_addr(st, kTmplDtor, {tmpl}, "cLocalGameTemplate::~cLocalGameTemplate");
    }
    if (template_key < 0) {
        call_guest_addr(st, kVecUintDtor, {ids}, "eastl::vector<unsigned>::~vector");
        return fmt("falhou: box %u_%u_%u não encontrado em %zu templates", want[0], want[1], want[2], ntemplates);
    }
    /* UID 0 = box da REGIÃO (não reivindicável): reivindica o 1º box de cidade da região */
    int32_t box_index = -1;
    const bool region_box = box_uid == 0;
    if ((call_guest_addr(st, kTmplGetBoxUIDs, {tmpl, outn, outuids}, "cLocalGameTemplate::GetBoxUIDs") & 0xFFFFFFFF) == 0) {
        const int32_t n = gload<int32_t>(outn);
        const uint64_t uids = gload<uint64_t>(outuids);
        for (int32_t k = 0; k < n && box_index < 0; ++k) {
            const int32_t u = gload<int32_t>(uids + 4 * uint64_t(k));
            if (region_box ? u != 0 : u == box_uid) box_index = k, box_uid = u;
        }
    }
    call_guest_addr(st, kTmplDtor, {tmpl}, "cLocalGameTemplate::~cLocalGameTemplate");
    call_guest_addr(st, kVecUintDtor, {ids}, "eastl::vector<unsigned>::~vector");
    if (box_index < 0) return "falhou: box UID fora de GetBoxUIDs";
    const uint64_t alloc = galloc(st, 0x20), name = galloc(st, 0x40), out_game = galloc(st, 16);
    const uint64_t gname = gstr(st, "sc-runtime");
    call_guest_addr(st, kAllocatorCtor, {alloc, 0}, "eastl::allocator::allocator");
    call_guest_addr(st, kStringCtor, {name, gname, alloc}, "eastl::string::string");
    gstore<int32_t>(out_game, -1);
    const uint32_t box_base = gload<uint32_t>(lsm + 0x64);
    const uint32_t rc_create = uint32_t(vcall(st, lsm, 0x120, {uint32_t(template_key), name, 0, out_game}, "cLocalSaveManager::CreateGame"));
    const int32_t game_id = gload<int32_t>(out_game);
    if (rc_create != 0 || game_id < 0) {
        call_guest_addr(st, kStringDtor, {name}, "eastl::string::~string");
        return fmt("falhou: CreateGame(template %d) rc %u", template_key, rc_create);
    }
    const uint32_t box_id = box_base + uint32_t(box_index);
    g_run.city_box_id = box_id;
    const uint32_t rc_claim = uint32_t(vcall(st, lsm, 0xb0, {uint32_t(game_id), box_id, name}, "cLocalSaveManager::ClaimBox"));
    call_guest_addr(st, kStringDtor, {name}, "eastl::string::~string");
    const bool req = (vcall(st, gam, 0xb0, {box_id}, "cGameAppMode::RequestLoadRegionGameOffline") & 0xFF) != 0;
    return fmt("%s: template %d, %sbox UID %d (índice %d) → jogo %d, box %u, ClaimBox rc %u, RequestLoadRegionGameOffline %s",
               req ? "pedido" : "falhou", template_key, region_box ? "região → 1º " : "", box_uid, box_index, game_id, box_id, rc_claim,
               req ? "aceito" : "recusado");
}

/* Estado da cidade + checkpoint do GB::cEcoGame da cidade ativa (chamado de dentro do _CGLFlushDrawable
 * do jogo, na thread principal: CpuCtx salvo e restaurado inteiro em volta das chamadas guest). */
inline void checkpoint(State &st, uint64_t frame) {
    const uint64_t app = call_guest_addr(st, kSpApp, {}, "SP::App");
    const uint64_t gam = app ? call_guest_addr(st, kGameAppMode, {app}, "SC::GameAppMode") : 0;
    const uint64_t city = gam ? gload<uint64_t>(gam + kActiveCityOff) : 0;
    const uint64_t ui = call_guest_addr(st, kGameUI, {}, "SC::GameUI");
    const uint32_t loading = ui ? gload<uint32_t>(ui + kUiLoadingOff) : 0;
    const uint8_t finalized = ui ? gload<uint8_t>(ui + kUiFinalizedOff) : 0;
    std::string out = fmt("app=%d gamemode=%d city=%d ui_loading=%u ui_finalized=%u", app != 0, gam != 0, city != 0, loading, unsigned(finalized));
    ++g_run.checkpoints;
    if (city && finalized && g_run.city_ready_flush < 0) g_run.city_ready_flush = int64_t(frame);
    if (city) {
        const uint64_t vptr = gload<uint64_t>(city);
        if (vptr != st.host(kEcoGameVtbl + 0x10))
            die(st, fmt("ActiveCity: vptr 0x%" PRIx64 " não é GB::cEcoGame (0x%" PRIx64 ")", vptr - st.loader->slide(), kEcoGameVtbl + 0x10));
        const uint32_t simticks = uint32_t(vcall(st, city, vt::kEgSimTicks, {}, "cEcoGame::SimTicks"));
        const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "cEcoGame::NumUnitSlots"));
        const uint32_t nvalid = uint32_t(vcall(st, city, vt::kEgNumValidUnitSlots, {}, "cEcoGame::NumValidUnitSlots"));
        const std::string path = checkpoint_dir(st) + "/" + st.opt.checkpoint_prefix + fmt("_f%06" PRIu64 ".egb", frame);
        const uint64_t fs = open_filestream(st, path, kAccessWrite, kCDCreateAlways, kShareRead);
        if (!fs) die(st, "FileStream::Open(escrita) falhou: " + path);
        const uint64_t ok = call_guest_addr(st, ga::kEcoGameWriteInternal, {city, fs}, "cEcoGame::WriteInternal (cidade ativa)");
        vcall(st, fs, vt::kStFlush, {}, "FileStream::Flush");
        close_filestream(st, fs);
        std::string hex;
        uint64_t size = 0;
        if (!(ok & 0xFF) || !file_sha256(path, &hex, &size)) die(st, fmt("cEcoGame::WriteInternal falhou no frame %" PRIu64, frame));
        st.checkpoints.push_back({fmt("f%" PRIu64, frame), fmt("%u", simticks), fmt("%" PRIu64, size), hex,
                                  st.opt.out_dir.empty() ? std::string("-") : path});
        if (st.opt.out_dir.empty()) ::unlink(path.c_str());
        out += fmt(" simticks=%u unit_slots=%u valid_units=%u save_bytes=%" PRIu64 " save_sha256=%s", simticks, nslots, nvalid, size, hex.c_str());
        ++g_run.city_checkpoints;
    }
    /* contadores GL/áudio: telemetria, NÃO fato — dependem do streaming assíncrono de recursos (threads de
     * carga × tempo de parede): medido oráculo × oráculo diferente no mesmo frame, com o save idêntico. */
    log(st, "scgame frame %" PRIu64 " %s", frame, counters_summary().c_str());
    if (!st.opt.out_dir.empty()) /* contagem por import (diagnóstico de divergência; os fatos têm o hash) */
        if (FILE *f = std::fopen((checkpoint_dir(st) + "/" + st.opt.checkpoint_prefix + fmt("_f%06" PRIu64 "_imports.tsv", frame)).c_str(), "w")) {
            for (size_t i = 0; i < g_ncounted; ++i)
                if (const uint64_t c = g_count[i].load(std::memory_order_relaxed)) std::fprintf(f, "%s\t%" PRIu64 "\n", g_name[i].c_str(), c);
            std::fprintf(f, "_CGLFlushDrawable\t%" PRIu64 "\n", g_flush_count.load(std::memory_order_relaxed));
            std::fclose(f);
        }
    fact(st, "scgame.frame." + fmt("%06" PRIu64, frame), out);
    log(st, "scgame frame %" PRIu64 " clock_ns=%" PRIu64, frame, sc_shims_det_clock_peek());
}

inline void send_mouse_move(State &st, GameplayState &gp, int32_t x, int32_t y) {
    if (!gp.ev_buf) gp.ev_buf = galloc(st, 0x30);
    uint8_t ev[0x28]{};
    const uint32_t dev = 2, typ = 7;
    const int64_t id = -1;
    const int32_t dx = x - gp.last_mx, dy = -(y - gp.last_my);
    std::memcpy(ev + 0x00, &dev, 4);
    std::memcpy(ev + 0x08, &id, 8);
    std::memcpy(ev + 0x10, &typ, 4);
    std::memcpy(ev + 0x14, &x, 4);
    std::memcpy(ev + 0x18, &y, 4);
    std::memcpy(ev + 0x1c, &dx, 4);
    std::memcpy(ev + 0x20, &dy, 4);
    std::memcpy(gptr(gp.ev_buf), ev, sizeof ev);
    call_guest_addr(st, kSendInputEvent, {gp.ev_buf}, "SendInputEvent(mouse_move)");
    gp.last_mx = x;
    gp.last_my = y;
    ++gp.mouse_events_sent;
}

inline void send_mouse_button(State &st, GameplayState &gp, uint32_t btn, bool down, int32_t x, int32_t y) {
    if (!gp.ev_buf) gp.ev_buf = galloc(st, 0x30);
    uint8_t ev[0x28]{};
    const uint32_t dev = 2, typ = 5, code = 1000 + btn;
    const int64_t id = -1;
    const uint8_t d = down ? 1 : 0;
    std::memcpy(ev + 0x00, &dev, 4);
    std::memcpy(ev + 0x08, &id, 8);
    std::memcpy(ev + 0x10, &typ, 4);
    std::memcpy(ev + 0x14, &code, 4);
    std::memcpy(ev + 0x18, &d, 1);
    std::memcpy(ev + 0x1c, &x, 4);
    std::memcpy(ev + 0x20, &y, 4);
    std::memcpy(gptr(gp.ev_buf), ev, sizeof ev);
    call_guest_addr(st, kSendInputEvent, {gp.ev_buf}, "SendInputEvent(mouse_btn)");
    ++gp.mouse_events_sent;
}

inline void send_mouse_wheel(State &st, GameplayState &gp, int32_t delta, int32_t x, int32_t y) {
    if (!gp.ev_buf) gp.ev_buf = galloc(st, 0x30);
    uint8_t ev[0x28]{};
    const uint32_t dev = 2, typ = 6;
    const int64_t id = -1;
    const float fdelta = float(delta) / 40.0f;
    std::memcpy(ev + 0x00, &dev, 4);
    std::memcpy(ev + 0x08, &id, 8);
    std::memcpy(ev + 0x10, &typ, 4);
    std::memcpy(ev + 0x14, &delta, 4);
    std::memcpy(ev + 0x18, &fdelta, 4);
    std::memcpy(ev + 0x1c, &x, 4);
    std::memcpy(ev + 0x20, &y, 4);
    std::memcpy(gptr(gp.ev_buf), ev, sizeof ev);
    call_guest_addr(st, kSendInputEvent, {gp.ev_buf}, "SendInputEvent(mouse_wheel)");
    ++gp.mouse_events_sent;
}

inline void send_key(State &st, GameplayState &gp, uint32_t vk, bool down, uint8_t mods = 0) {
    if (!gp.ev_buf) gp.ev_buf = galloc(st, 0x30);
    uint8_t ev[0x28]{};
    const uint32_t dev = 4, typ = 1;
    const int64_t id = -1;
    const uint8_t d = down ? 1 : 0;
    std::memcpy(ev + 0x00, &dev, 4);
    std::memcpy(ev + 0x08, &id, 8);
    std::memcpy(ev + 0x10, &typ, 4);
    std::memcpy(ev + 0x14, &vk, 4);
    std::memcpy(ev + 0x18, &mods, 1);
    std::memcpy(ev + 0x19, &d, 1);
    std::memcpy(gptr(gp.ev_buf), ev, sizeof ev);
    call_guest_addr(st, kSendInputEvent, {gp.ev_buf}, "SendInputEvent(key)");
    ++gp.mouse_events_sent;
}

/* Passo determinístico de gameplay (--gameplay-script layers|tools|disasters|all|deep) sobre a cidade ativa. */
inline void gameplay_step(State &st, uint64_t frame) {
    const std::string &mode = st.opt.gameplay_script;
    if (mode.empty()) return;
    const uint64_t app = call_guest_addr(st, kSpApp, {}, "SP::App");
    const uint64_t gam = app ? call_guest_addr(st, kGameAppMode, {app}, "SC::GameAppMode") : 0;
    const uint64_t city = gam ? gload<uint64_t>(gam + kActiveCityOff) : 0;
    const uint64_t ui = call_guest_addr(st, kGameUI, {}, "SC::GameUI");
    const uint8_t finalized = ui ? gload<uint8_t>(ui + kUiFinalizedOff) : 0;
    if (!city || !ui || !finalized) return;

    GameplayState &gp = g_run.gp;
    if (!gp.initialized) {
        gp.initialized = true;
        gp.ready_frame = frame;
        if (g_run.city_ready_flush < 0) g_run.city_ready_flush = int64_t(frame);
        /* Velocidade Cheetah (3) para exercitar muito mais SimTicks/regras na janela de frames */
        vcall(st, ui, kUiSetGameSpeedVt, {3}, "cGameUI::SetGameSpeed(3)");

        /* Descobre layers disponíveis em SC::cLayerManager */
        const uint64_t lm = vcall(st, ui, kUiLayerManagerVt, {}, "cGameUI::LayerManager");
        if (lm) {
            const uint32_t nl = uint32_t(call_guest_addr(st, kLayerVecSize, {lm + kLayerVecOff}, "mLayers::size"));
            gp.num_layers = std::min<uint32_t>(nl, 256);
        }

        /* Descobre 1 ferramenta por classe distinta (vptr único) + todas as unidades de desastre via cTool */
        const uint32_t nt = uint32_t(vcall(st, ui, kUiNumToolsVt, {}, "cGameUI::NumTools"));
        gp.num_tools = std::min<uint32_t>(nt, 4096);
        const uint64_t vp_tornado = st.host(kVtblToolTornado + 0x10);
        const uint64_t vp_ufo = st.host(kVtblToolUFO + 0x10);
        const uint64_t vp_dplop = st.host(kVtblToolDisasterPlop + 0x10);
        const uint64_t vp_mtest = st.host(kVtblToolMonsterTester + 0x10);
        const uint64_t vp_road = st.host(kVtblToolPathPlacer + 0x10);
        const uint64_t vp_zone = st.host(kVtblToolMetaLotZone + 0x10);
        const uint64_t vp_plop = st.host(kVtblToolPlop + 0x10);
        const uint64_t vp_doze = st.host(kVtblToolBulldozer + 0x10);
        const bool is_deep = (mode == "deep");
        std::vector<uint64_t> seen_vptrs;
        uint32_t road_cnt = 0, zone_cnt = 0, plop_cnt = 0;
        std::vector<int32_t> seen_disaster_entries;
        for (uint32_t i = 0; i < gp.num_tools; ++i) {
            const uint64_t tp = vcall(st, ui, kUiToolFromIndexVt, {i}, "cGameUI::ToolFromIndex");
            if (!tp) continue;
            const uint64_t vp = gload<uint64_t>(tp);
            const bool is_disaster_tool = (vp == vp_tornado || vp == vp_ufo || vp == vp_dplop || vp == vp_mtest);
            bool take = false;
            if (is_deep && is_disaster_tool) {
                /* no modo deep os desastres são disparados de forma controlada na Fase C (--disaster-idx) */
                take = false;
            } else if (std::find(seen_vptrs.begin(), seen_vptrs.end(), vp) == seen_vptrs.end()) {
                seen_vptrs.push_back(vp);
                take = true;
            } else if (is_deep) {
                if (vp == vp_road && road_cnt < 4) { take = true; ++road_cnt; }
                else if (vp == vp_zone && zone_cnt < 3) { take = true; ++zone_cnt; }
                else if (vp == vp_plop && plop_cnt < 4) { take = true; ++plop_cnt; }
            }
            if (take) {
                gp.unique_tool_indices.push_back(int32_t(i));
                gp.unique_tool_vptrs.push_back(vp);
            }
            (void)vp_doze;
            if (vp == vp_tornado || vp == vp_ufo || vp == vp_dplop || vp == vp_mtest) {
                const uint32_t uid = gload<uint32_t>(tp + 0x38); /* cTool::mnTargetUnitEntryId (FNV ID) */
                const int32_t uentry = int32_t(vcall(st, tp, kToolTargetUnitIdxVt, {}, "cTool::GetTargetUnitEntryIndex"));
                const int32_t key = uid ? int32_t(uid) : uentry;
                if (key != 0 && std::find(seen_disaster_entries.begin(), seen_disaster_entries.end(), key) == seen_disaster_entries.end()) {
                    seen_disaster_entries.push_back(key);
                    gp.disaster_entries.emplace_back(uid != 0 ? 1 : 0, key);
                }
            }
        }
        if (st.opt.disaster_idx >= 0) {
            if (size_t(st.opt.disaster_idx) < gp.disaster_entries.size()) {
                auto picked = gp.disaster_entries[size_t(st.opt.disaster_idx)];
                gp.disaster_entries.clear();
                gp.disaster_entries.push_back(picked);
            } else {
                gp.disaster_entries.clear();
            }
        }
        fact(st, "scgame.gameplay.init",
             fmt("ready_frame=%" PRIu64 " mode=%s layers=%u tools=%u unique_tool_classes=%zu disaster_types=%zu",
                 frame, mode.c_str(), gp.num_layers, gp.num_tools, gp.unique_tool_indices.size(), gp.disaster_entries.size()));
        return;
    }

    const uint64_t dt_frame = frame - gp.ready_frame;
    const bool is_deep = (mode == "deep");
    const bool is_debug = (mode == "debug");
    const bool is_all_dis = (mode == "all_disasters");
    const bool is_build = (mode == "build" || mode == "build_det");
    const bool build_allow_curvy = (mode == "build");
    const bool do_layers = (mode == "layers" || mode == "all" || is_deep);
    const bool do_tools = (mode == "tools" || mode == "all" || is_deep);
    const bool do_disasters = (mode == "disasters" || mode == "all" || is_deep);

    /* Fase E (--gameplay-script build|build_det): câmeras Glide+WASD(Ortho), sondagem de terreno,
     * construção real com commit de estradas (modos 0..4), upgrade/beautify/downgrade, zonas R/C/I+dezone,
     * plops, bulldozer+confirmação, skybridge e 200 SimTicks para desenvolvimento das zonas. */
    if (is_build) {
        const uint32_t step = gp.build_step++;
        /* Passo 0: descobre ferramentas por classe e guarda câmera original */
        if (step == 0) {
            const uint64_t vp_road = st.host(kVtblToolPathPlacer + 0x10);
            const uint64_t vp_zone = st.host(kVtblToolMetaLotZone + 0x10);
            const uint64_t vp_plop = st.host(kVtblToolPlop + 0x10);
            const uint64_t vp_doze = st.host(kVtblToolBulldozer + 0x10);
            const uint64_t vp_psel = st.host(kVtblToolPathSelector + 0x10);
            const uint64_t vp_skyb = st.host(kVtblToolSkybridge + 0x10);
            for (uint32_t i = 0; i < gp.num_tools; ++i) {
                const uint64_t t = vcall(st, ui, kUiToolFromIndexVt, {i}, "ToolFromIndex(build)");
                if (!t) continue;
                const uint64_t vp = gload<uint64_t>(t);
                if (vp == vp_road && gp.road_tools.size() < 6) gp.road_tools.push_back(int32_t(i));
                else if (vp == vp_zone && gp.zone_tools.size() < 8) gp.zone_tools.push_back(int32_t(i));
                else if (vp == vp_plop && gp.plop_tools.size() < 6) gp.plop_tools.push_back(int32_t(i));
                else if (vp == vp_doze && gp.doze_tool < 0) gp.doze_tool = int32_t(i);
                else if (vp == vp_psel && gp.path_sel_tool < 0) gp.path_sel_tool = int32_t(i);
                else if (vp == vp_skyb && gp.skybridge_tool < 0) gp.skybridge_tool = int32_t(i);
            }
            /* Exercita Glide (wheel + Q/E/Z/X + CameraDirector + ExecuteCamera) */
            send_mouse_wheel(st, gp, 120, 640, 360);
            send_mouse_wheel(st, gp, -120, 640, 360);
            send_mouse_button(st, gp, 2, true, 640, 360); /* right-drag orbit */
            const uint64_t dir = call_guest_addr(st, kCamDirector, {}, "SC::CameraDirector");
            if (dir) {
                call_guest_addr(st, kCamDirIsFollowing, {dir}, "ActiveCameraIsFollowingAgent");
                call_guest_addr(st, kCamDirUnFollow, {dir}, "UnFollow");
                call_guest_addr(st, kCamDirRestoreProp, {dir}, "RestoreProp");
            }
            call_guest_addr(st, kExecGameCommand, {ui, gstr(st, "camera/rotate/0.25"), gstr(st, ""), 0}, "EGC(camera/rotate)");
            call_guest_addr(st, kExecGameCommand, {ui, gstr(st, "camera/zoom/0.5"), gstr(st, ""), 0}, "EGC(camera/zoom)");
            return;
        }
        if (step == 1) { send_mouse_move(st, gp, 720, 390); return; }
        if (step == 2) { send_mouse_button(st, gp, 2, false, 720, 390); return; }
        /* Passos 3..14: ativa WASD camera, exercita W/A/S/D/R/F + Shift/Ctrl/Alt + right-drag + Ortho + MatchViewer, restaura Glide */
        if (step == 3) {
            const uint64_t cmgr = vcall(st, app, kAppCameraMgrVt, {}, "cApp::CameraManager");
            if (cmgr) {
                const uint32_t cur_id = uint32_t(vcall(st, cmgr, kCamMgrActiveIdVt, {}, "ActiveControllerID"));
                const uint32_t nc = uint32_t(vcall(st, cmgr, kCamMgrNumVt, {}, "NumControllers"));
                const uint64_t vp_wasd = st.host(kVtblWASDCam + 0x10);
                int32_t wasd_idx = -1;
                for (uint32_t i = 0; i < nc && i < 32; ++i) {
                    const uint64_t c = vcall(st, cmgr, kCamMgrByIdxVt, {i}, "ControllerByIndex");
                    if (!c) continue;
                    const uint32_t cid = uint32_t(vcall(st, cmgr, 0xa8, {i}, "ControllerIDByIndex"));
                    if (cid == cur_id) gp.saved_cam_idx = int32_t(i);
                    if (gload<uint64_t>(c) == vp_wasd) { wasd_idx = int32_t(i); gp.wasd_cam_ptr = c; }
                }
                if (wasd_idx >= 0) {
                    vcall(st, cmgr, kCamMgrSetActiveIdxVt, {uint64_t(wasd_idx)}, "SetActiveControllerByIndex(WASD)");
                    ++gp.camera_ops;
                }
            }
            return;
        }
        if (step >= 4 && step <= 9) {
            static constexpr uint32_t kWasdKeys[6] = {0x57, 0x41, 0x53, 0x44, 0x52, 0x46}; /* W A S D R F */
            static constexpr uint8_t kMods[6] = {0x00, 0x01, 0x02, 0x04, 0x01, 0x00};
            const uint32_t ki = step - 4;
            send_key(st, gp, kWasdKeys[ki], true, kMods[ki]);
            if (ki == 0) send_mouse_button(st, gp, 2, true, 640, 360);
            else if (ki == 1) send_mouse_move(st, gp, 700, 380);
            else if (ki == 2) send_mouse_button(st, gp, 2, false, 700, 380);
            return;
        }
        if (step == 10) {
            static constexpr uint32_t kWasdKeys[6] = {0x57, 0x41, 0x53, 0x44, 0x52, 0x46};
            for (uint32_t vk : kWasdKeys) send_key(st, gp, vk, false, 0);
            if (gp.wasd_cam_ptr) {
                call_guest_addr(st, kWasdSetOrtho, {gp.wasd_cam_ptr, 1}, "WASD::SetUseOrthographic(1)");
                send_key(st, gp, 0x57, true, 0);
                send_key(st, gp, 0x52, true, 0);
            }
            return;
        }
        if (step == 11) {
            send_key(st, gp, 0x57, false, 0);
            send_key(st, gp, 0x52, false, 0);
            if (gp.wasd_cam_ptr) call_guest_addr(st, kWasdSetOrtho, {gp.wasd_cam_ptr, 0}, "WASD::SetUseOrthographic(0)");
            if (gp.saved_cam_idx >= 0) {
                const uint64_t cmgr = vcall(st, app, kAppCameraMgrVt, {}, "cApp::CameraManager");
                if (cmgr) vcall(st, cmgr, kCamMgrSetActiveIdxVt, {uint64_t(gp.saved_cam_idx)}, "RestoreCamera");
            }
            return;
        }
        /* Passo 12: sonda grade na tela para achar um ponto garantido dentro do terreno edificável */
        if (step == 12) {
            const uint64_t vec_buf = galloc(st, 16);
            const uint64_t ok_buf = galloc(st, 8);
            bool found = false;
            for (int32_t sy = 260; sy <= 520 && !found; sy += 40) {
                for (int32_t sx = 340; sx <= 940 && !found; sx += 60) {
                    send_mouse_move(st, gp, sx, sy);
                    gstore<uint8_t>(ok_buf, 0);
                    const uint64_t r = vcall(st, ui, kUiCityGroundVt, {vec_buf, 1, ok_buf}, "CityGroundLocationUnderCursor");
                    if ((r & 0xFF) && gload<uint8_t>(ok_buf)) {
                        gp.ground_x = sx;
                        gp.ground_y = sy;
                        found = true;
                    }
                }
            }
            return;
        }
        /* Passos 13..87 (5 estradas x 15 frames): modos 1,2,3,4 (+ 0 Curvy no modo build) com hover+drag+commit+settle */
        if (step >= 13 && step < 88 && !gp.road_tools.empty()) {
            const uint32_t idx = (step - 13) / 15;
            const uint32_t sub = (step - 13) % 15;
            const uint32_t mode_seq[5] = {1, 2, 3, 4, build_allow_curvy ? 0u : 1u};
            const int32_t ti = gp.road_tools[idx % gp.road_tools.size()];
            const int32_t x0 = std::clamp(gp.ground_x - 120 + int32_t(idx) * 30, 120, 1100);
            const int32_t y0 = std::clamp(gp.ground_y - 60 + int32_t(idx) * 18, 120, 600);
            const int32_t x1 = std::clamp(x0 + 220, 140, 1160);
            const int32_t y1 = std::clamp(y0 + 140, 140, 620);
            if (sub == 0) {
                vcall(st, ui, kUiActivateToolVt, {uint64_t(ti)}, "UIActivateTool(road)");
                const char *ms = (mode_seq[idx] == 0) ? "0" : (mode_seq[idx] == 1) ? "1" : (mode_seq[idx] == 2) ? "2" : (mode_seq[idx] == 3) ? "3" : "4";
                call_guest_addr(st, kExecRoadDrawType, {ui, gstr(st, ms)}, "ExecuteRoadDrawType");
                send_mouse_move(st, gp, x0, y0);
            } else if (sub == 1 || sub == 2) {
                /* Hover perto de estradas: aciona UpdateGuidePaths + cCurveOffsetter */
                send_mouse_move(st, gp, x0 + int32_t(sub) * 10, y0 + int32_t(sub) * 6);
            } else if (sub == 3) {
                send_mouse_button(st, gp, 0, true, x0, y0);
            } else if (sub >= 4 && sub <= 9) {
                const int32_t k = int32_t(sub - 3);
                const int32_t mx = x0 + (x1 - x0) * k / 6;
                const int32_t my = y0 + (y1 - y0) * k / 6 + ((mode_seq[idx] == 3 || mode_seq[idx] == 0) ? (k == 3 ? -35 : 0) : 0);
                send_mouse_move(st, gp, mx, my);
            } else if (sub == 10) {
                send_mouse_button(st, gp, 0, false, x1, y1); /* CommitRoad! */
                ++gp.tools_exercised;
            } else if (sub == 13) {
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(road)");
            }
            return;
        }
        /* Passos 88..97: cToolPathSelector (seleciona estrada + Upgrade/Beautify/Downgrade) */
        if (step >= 88 && step < 98 && gp.path_sel_tool >= 0) {
            const uint32_t sub = step - 88;
            if (sub == 0) {
                vcall(st, ui, kUiActivateToolVt, {uint64_t(gp.path_sel_tool)}, "UIActivateTool(PathSelector)");
                send_mouse_move(st, gp, gp.ground_x, gp.ground_y);
            } else if (sub == 2) {
                send_mouse_button(st, gp, 0, true, gp.ground_x, gp.ground_y);
            } else if (sub == 3) {
                send_mouse_button(st, gp, 0, false, gp.ground_x, gp.ground_y);
            } else if (sub == 5) {
                vcall(st, ui, kUiToolMessageVt, {0xb4940de6u, 0}, "UIToolMessage(DoUpgrade)");
            } else if (sub == 6) {
                vcall(st, ui, kUiToolMessageVt, {0x96e61631u, 0}, "UIToolMessage(Beautify)");
            } else if (sub == 7) {
                vcall(st, ui, kUiToolMessageVt, {0x4f12e6b7u, 0}, "UIToolMessage(Downgrade)");
            } else if (sub == 9) {
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(PathSelector)");
                ++gp.tools_exercised;
            }
            return;
        }
        /* Passos 98..161 (8 ferramentas cToolMetaLotZone x 8 frames: R/C/I + dezone + Cmd flood-fill) */
        if (step >= 98 && step < 162 && !gp.zone_tools.empty()) {
            const uint32_t idx = (step - 98) / 8;
            const uint32_t sub = (step - 98) % 8;
            if (idx < gp.zone_tools.size()) {
                const int32_t ti = gp.zone_tools[idx];
                const int32_t zx0 = std::clamp(gp.ground_x - 80 + int32_t(idx % 4) * 45, 120, 1100);
                const int32_t zy0 = std::clamp(gp.ground_y - 30 + int32_t(idx / 4) * 45, 120, 600);
                const int32_t zx1 = std::clamp(zx0 + 160, 140, 1160);
                const int32_t zy1 = std::clamp(zy0 + 90, 140, 620);
                if (sub == 0) {
                    vcall(st, ui, kUiActivateToolVt, {uint64_t(ti)}, "UIActivateTool(zone)");
                    send_mouse_move(st, gp, zx0, zy0);
                } else if (sub == 1) {
                    if (idx == 0) send_key(st, gp, 0x5B, true, 0x10); /* Cmd flood-fill */
                    send_mouse_button(st, gp, 0, true, zx0, zy0);
                } else if (sub == 2 || sub == 3 || sub == 4) {
                    const int32_t k = int32_t(sub - 1);
                    send_mouse_move(st, gp, zx0 + (zx1 - zx0) * k / 3, zy0 + (zy1 - zy0) * k / 3);
                } else if (sub == 5) {
                    send_mouse_button(st, gp, 0, false, zx1, zy1); /* ApplyStack! */
                    if (idx == 0) send_key(st, gp, 0x5B, false, 0);
                    ++gp.tools_exercised;
                } else if (sub == 7) {
                    vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(zone)");
                }
            }
            return;
        }
        /* Passos 162..197 (6 cToolPlop x 6 frames: hover próximo à estrada + clique para CommitPlopTransform) */
        if (step >= 162 && step < 198 && !gp.plop_tools.empty()) {
            const uint32_t idx = (step - 162) / 6;
            const uint32_t sub = (step - 162) % 6;
            if (idx < gp.plop_tools.size()) {
                const int32_t px = std::clamp(gp.ground_x - 60 + int32_t(idx) * 35, 120, 1140);
                const int32_t py = std::clamp(gp.ground_y + 20, 120, 600);
                if (sub == 0) {
                    vcall(st, ui, kUiActivateToolVt, {uint64_t(gp.plop_tools[idx])}, "UIActivateTool(plop)");
                    send_mouse_move(st, gp, px, py);
                } else if (sub == 2) {
                    send_mouse_button(st, gp, 0, true, px, py);
                } else if (sub == 3) {
                    send_mouse_button(st, gp, 0, false, px, py);
                    ++gp.tools_exercised;
                } else if (sub == 5) {
                    vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(plop)");
                }
            }
            return;
        }
        /* Passos 198..211: cToolBulldozer + confirmação (UIToolMessage 0x3d8344be) + cToolSkybridge */
        if (step >= 198 && step < 208 && gp.doze_tool >= 0) {
            const uint32_t sub = step - 198;
            if (sub == 0) {
                vcall(st, ui, kUiActivateToolVt, {uint64_t(gp.doze_tool)}, "UIActivateTool(bulldozer)");
                send_mouse_move(st, gp, gp.ground_x, gp.ground_y);
            } else if (sub == 2) {
                send_mouse_button(st, gp, 0, true, gp.ground_x, gp.ground_y);
            } else if (sub == 3) {
                send_mouse_move(st, gp, gp.ground_x + 40, gp.ground_y + 20);
            } else if (sub == 4) {
                send_mouse_button(st, gp, 0, false, gp.ground_x + 40, gp.ground_y + 20);
            } else if (sub == 5 || sub == 6) {
                vcall(st, ui, kUiToolMessageVt, {0x3d8344beu, 0}, "UIToolMessage(ConfirmDemolish)");
            } else if (sub == 8) {
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(bulldozer)");
                ++gp.tools_exercised;
            }
            return;
        }
        if (step >= 208 && step < 216 && gp.skybridge_tool >= 0) {
            const uint32_t sub = step - 208;
            if (sub == 0) {
                vcall(st, ui, kUiActivateToolVt, {uint64_t(gp.skybridge_tool)}, "UIActivateTool(skybridge)");
                send_mouse_move(st, gp, gp.ground_x, gp.ground_y);
            } else if (sub == 2) {
                send_mouse_button(st, gp, 0, true, gp.ground_x, gp.ground_y);
            } else if (sub == 3) {
                send_mouse_button(st, gp, 0, false, gp.ground_x, gp.ground_y);
                send_mouse_move(st, gp, gp.ground_x + 120, gp.ground_y + 60);
            } else if (sub == 5) {
                send_mouse_button(st, gp, 0, true, gp.ground_x + 120, gp.ground_y + 60);
            } else if (sub == 6) {
                send_mouse_button(st, gp, 0, false, gp.ground_x + 120, gp.ground_y + 60);
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(skybridge)");
                ++gp.tools_exercised;
            }
            return;
        }
        /* Passos finais: avança 200 SimTicks para zonas desenvolverem e carros/pedestres circularem */
        if (gp.sim_boost_steps < 10) {
            vcall(st, city, vt::kEgUpdateBySimTicks, {20}, "cEcoGame::UpdateBySimTicks(build_grow)");
            gp.extra_simticks += 20;
            ++gp.sim_boost_steps;
        }
        return;
    }

    /* Fase C2 (--gameplay-script all_disasters): spawna cada um dos 11 desastres reais direto por unit ID
     * (cDisasterGame::UnitCreate 0x1009f27c0) sem destruí-lo aos 30 frames, + SimTicks para física/destruição! */
    if (is_all_dis) {
        static constexpr uint32_t kDirectDisasterIds[] = {
            0x62D8063Eu, /* 0: cMeteor */
            0xA5800DC3u, /* 1: cMeteorShower */
            0xAD947E95u, /* 2: Earthquake (tipo 4) */
            0x476A98C7u, /* 3: cUFO */
            0x9A2BAEE8u, /* 4: cTornado */
            0x6F2F494Bu, /* 5: cUFORaid */
            0x919112A7u, /* 6: cRobot (Dr. Vu / Giant Robot) */
            0x98D87D5Bu, /* 7: cZombieNight */
            0xF4DD2331u, /* 8: cMonster (Big Lizard / Godzilla) */
            0xABA3E948u, /* 9: cRainCloud */
            0x16B6745Bu, /* 10: cSpaceRobot */
        };
        constexpr int32_t kNumDirect = int32_t(sizeof(kDirectDisasterIds) / sizeof(kDirectDisasterIds[0]));
        if (gp.disasters_spawned == 0) {
            const int32_t pick = (st.opt.disaster_idx >= 0 && st.opt.disaster_idx < kNumDirect) ? st.opt.disaster_idx : -1;
            const int32_t lo = (pick >= 0) ? pick : 0;
            const int32_t hi = (pick >= 0) ? pick + 1 : kNumDirect;
            const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "NumUnitSlots"));
            uint64_t xf_buf = galloc(st, ga::kSPTransformSize);
            for (int32_t di = lo; di < hi; ++di) {
                bool have_xf = false;
                const uint32_t start = nslots ? uint32_t((di * 11) % nslots) : 0;
                for (uint32_t off = 0; off < nslots; ++off) {
                    const uint32_t s = (start + off) % nslots;
                    if (call_guest_addr(st, ga::kEgUnitIsValid, {city, s}, "UnitIsValid") & 0xFF) {
                        const uint64_t u = call_guest_addr(st, ga::kEgUnitFromSlot, {city, s}, "UnitFromSlot");
                        if (u) {
                            std::memcpy(gptr(xf_buf), gptr(u + ga::kEcoUnitTransformOff), ga::kSPTransformSize);
                            have_xf = true;
                            break;
                        }
                    }
                }
                if (have_xf) {
                    const int32_t slot = int32_t(vcall(st, city, vt::kEgCreateUnitId, {kDirectDisasterIds[di], xf_buf, 0}, "CreateUnit(direct_disaster)"));
                    log(st, "scgame all_disasters frame %" PRIu64 ": idx=%d id=0x%08x -> slot=%d", frame, di, kDirectDisasterIds[di], slot);
                    if (slot >= 0) ++gp.disasters_spawned;
                }
            }
            if (gp.disasters_spawned == 0) gp.disasters_spawned = 1; /* evita loop infinito se falhar */
        } else if (dt_frame % 2 == 0 && gp.extra_simticks < 600) {
            vcall(st, city, vt::kEgUpdateBySimTicks, {10}, "cEcoGame::UpdateBySimTicks(all_disasters)");
            gp.extra_simticks += 10;
        }
        return;
    }

    /* Fase D (--gameplay-script debug): CheatManager, ExecuteGameCommand, EditorUI, ToolRegion, GreatWorks, LocalSaveManager */
    if (is_debug) {
        auto run_egc = [&](const char *line, const char *cheat = "") {
            const uint64_t lbuf = gstr(st, line);
            const uint64_t cbuf = gstr(st, cheat);
            const uint64_t r = call_guest_addr(st, kExecGameCommand, {ui, lbuf, cbuf, 0}, "SC::ExecuteGameCommand");
            if (r & 0xFF) ++gp.debug_cmds_ok;
        };
        auto find_valid_slot = [&]() -> int32_t {
            const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "NumUnitSlots"));
            for (uint32_t s = 0; s < nslots; ++s) {
                if (call_guest_addr(st, ga::kEgUnitIsValid, {city, s}, "UnitIsValid") & 0xFF) return int32_t(s);
            }
            return -1;
        };
        switch (gp.debug_step++) {
        case 0: {
            /* 1. CheatManager: help / option / framemetric / history / clear */
            const uint64_t cm = call_guest_addr(st, kCheatManager, {}, "SP::CheatManager");
            if (cm) {
                for (const char *c : {"help", "help full", "option", "framemetric -Status", "framemetric -Start",
                                      "history", "framemetric -Stop", "framemetric -Reset", "clear"}) {
                    vcall(st, cm, kCmRunCheatVt, {gstr(st, c)}, c);
                    ++gp.debug_cmds_ok;
                }
                vcall(st, cm, kCmLastErrorVt, {}, "LastErrorMessage");
            }
            run_egc("runCheat", "help");
            break;
        }
        case 1: {
            /* 2. ExecuteGameCommand: câmera, velocidade, layers, alertas, balões, iluminação */
            run_egc("setSpeed/3");
            run_egc("unpause");
            run_egc("toggleLayer/0/t");
            run_egc("toggleLayer/0/f");
            run_egc("showCityRegionData/0");
            run_egc("showAllSpeechBalloons");
            run_egc("lockCamera");
            run_egc("unlockCamera");
            run_egc("moveCamera/512,64,512/100/0.5/0.5");
            run_egc("deselectTool");
            run_egc("deselectUnit");
            const int32_t s = find_valid_slot();
            if (s >= 0) {
                const uint64_t rv = vcall(st, city, vt::kEgRefFromUnitSlot, {uint64_t(s)}, "RefFromUnitSlot");
                const int32_t slot_id = int32_t(rv & 0xFFFFFFFFu);
                const uint32_t gen = uint32_t(rv >> 32);
                const std::string ref_s = fmt("%d,%u", slot_id, gen);
                vcall(st, ui, kUiSetSelectedUnitVt, {uint64_t(s)}, "SetSelectedUnit");
                run_egc(("zoomToUnit/" + ref_s).c_str());
                run_egc("zoomToUnit/selected");
                run_egc(("setUnitVisibility/" + ref_s + "/true").c_str());
                run_egc(("zoomToSpeechBalloon/" + ref_s).c_str());
                run_egc(("setSpeechBalloonTarget/" + ref_s + "/1").c_str());
                run_egc(("activateVignette/" + ref_s + "/0/0").c_str());
                run_egc(("deactivateVignette/" + ref_s + "/0").c_str());
            }
            break;
        }
        case 2: {
            /* 3. Building editor (SC::cEditorUI): consultar + ativar sobre unidade editável */
            const uint64_t ed = vcall(st, ui, kUiEditorVt, {}, "cGameUI::Editor");
            if (ed) {
                const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "NumUnitSlots"));
                const uint64_t ref_buf = galloc(st, 16);
                bool activated = false;
                for (uint32_t s = 0; s < nslots && s < 256; ++s) {
                    if (!(call_guest_addr(st, ga::kEgUnitIsValid, {city, s}, "UnitIsValid") & 0xFF)) continue;
                    const uint64_t is_ed = call_guest_addr(st, kEdIsEditable, {ed, s}, "cEditorUI::IsEditable");
                    call_guest_addr(st, kEdCanEditUnit, {ed, s}, "cEditorUI::CanEditUnit");
                    call_guest_addr(st, kEdCanMoveUnit, {ed, s}, "cEditorUI::CanMoveUnit");
                    if ((is_ed & 0xFF) && !activated) {
                        const uint64_t rv = vcall(st, city, vt::kEgRefFromUnitSlot, {s}, "RefFromUnitSlot");
                        gstore<uint64_t>(ref_buf, rv);
                        call_guest_addr(st, kEdActivate, {ed, ref_buf}, "cEditorUI::Activate");
                        call_guest_addr(st, kEdModuleLimit, {ed, 0}, "cEditorUI::GetModuleLimitCount");
                        activated = true;
                        ++gp.debug_cmds_ok;
                    }
                }
            }
            break;
        }
        case 3: {
            const uint64_t ed = vcall(st, ui, kUiEditorVt, {}, "cGameUI::Editor");
            if (ed) call_guest_addr(st, kEdDeactivate, {ed}, "cEditorUI::Deactivate");
            break;
        }
        case 4: {
            /* 4. Region tool (SC::cToolRegion) + cGameAppMode getters */
            vcall(st, gam, kGamRegionVt, {}, "cGameAppMode::Region");
            vcall(st, gam, kGamOwnedVt, {}, "IsActiveCityOwned");
            const uint32_t nc = uint32_t(vcall(st, gam, kGamNumCitiesVt, {}, "NumCities"));
            for (uint32_t i = 0; i < nc && i < 4; ++i) {
                vcall(st, gam, kGamCityGameVt, {i}, "CityGame");
                const uint32_t uid = uint32_t(vcall(st, gam, kGamCityUidVt, {i}, "CityUID"));
                vcall(st, gam, kGamCityIdxFromUidVt, {uid}, "CityIndexFromUID");
            }
            vcall(st, gam, kGamLastCityUidVt, {}, "LastActiveCityUID");
            vcall(st, gam, kGamLastBoxIdVt, {}, "LastActiveCityBoxID");
            vcall(st, gam, kGamRegionIdVt, {}, "RegionID");
            vcall(st, gam, kGamActiveCityUidVt, {}, "ActiveCityUID");
            vcall(st, gam, kGamActiveCityBoxVt, {}, "ActiveCityBoxID");
            const uint64_t vp_reg = st.host(kVtblToolRegion + 0x10);
            for (uint32_t i = 0; i < gp.num_tools; ++i) {
                const uint64_t t = vcall(st, ui, kUiToolFromIndexVt, {i}, "ToolFromIndex");
                if (t && gload<uint64_t>(t) == vp_reg) {
                    gp.region_tool_idx = int32_t(i);
                    vcall(st, ui, kUiActivateToolVt, {i}, "UIActivateTool(cToolRegion)");
                    ++gp.debug_cmds_ok;
                    break;
                }
            }
            break;
        }
        case 5: {
            if (gp.region_tool_idx >= 0) {
                const uint64_t t = vcall(st, ui, kUiToolFromIndexVt, {uint64_t(gp.region_tool_idx)}, "ToolFromIndex(reg)");
                if (t) {
                    const uint64_t n = call_guest_addr(st, kVecBBoxSize, {t + kTrUnitsOff}, "cToolRegion::units.size");
                    const uint64_t box_ids_ptr = gload<uint64_t>(t + kTrBoxIdsOff);
                    const uint64_t out_idx = galloc(st, 8);
                    for (uint64_t i = 0; i < n && i < 4; ++i) {
                        call_guest_addr(st, kTrSetSelected, {t, i}, "cToolRegion::SetSelectedRegionUnit");
                        call_guest_addr(st, kTrSendZoom, {t, i}, "cToolRegion::SendZoomToRegionUnitMessage");
                        if (box_ids_ptr) {
                            const uint32_t bid = gload<uint32_t>(box_ids_ptr + 4 * i);
                            call_guest_addr(st, kTrIdxFromBoxId, {t, bid, out_idx}, "GetRegionUnitIndexFromRegionBoxID");
                        }
                    }
                    call_guest_addr(st, kTrDeselect, {t}, "cToolRegion::DeselectRegionUnit");
                }
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(cToolRegion)");
                gp.region_tool_idx = -1;
            }
            break;
        }
        case 6: {
            /* 5. Great Works contributors (reload=0 e reload=1) */
            call_guest_addr(st, kGamRequestGreatWorks, {gam, 0}, "RequestGreatWorksContributors(0)");
            run_egc("requestGreatWorksContributors");
            call_guest_addr(st, kGamRequestGreatWorks, {gam, 1}, "RequestGreatWorksContributors(1)");
            ++gp.debug_cmds_ok;
            break;
        }
        case 7: {
            /* 6. LocalSaveManager: consultas, metadata JSON roundtrip, CommitGame, CopyGame + DeleteGame */
            const uint64_t lsm = call_guest_addr(st, kLocalSaveManager, {}, "LocalSaveManager");
            if (lsm && gload<uint64_t>(lsm) == st.host(kLsmVtbl + 0x10)) {
                const uint64_t pi = galloc(st, 32);
                vcall(st, lsm, kLsmCurGameIdVt, {pi}, "GetCurrentGameId");
                const int32_t gid = gload<int32_t>(pi);
                vcall(st, lsm, kLsmGameGroupVt, {uint32_t(gid), pi + 4}, "GetGameGroupId");
                const int32_t grp = gload<int32_t>(pi + 4);
                vcall(st, lsm, kLsmGameFromGroupVt, {uint32_t(grp)}, "GetGameFromGroupId");
                vcall(st, lsm, kLsmTemplateTypeVt, {uint32_t(gid), pi + 8}, "GetGameTemplateType");
                if (g_run.city_box_id) {
                    vcall(st, lsm, kLsmBoxMetaVt, {uint32_t(gid), g_run.city_box_id}, "GetGameBoxMetaData");
                    vcall(st, lsm, kLsmBoxUidGBVt, {uint32_t(gid), g_run.city_box_id}, "GetBoxUIDFromBoxId");
                }
                const uint64_t dir_sz = galloc(st, 8);
                vcall(st, lsm, kLsmDirSizeVt, {uint32_t(gid), dir_sz}, "GetGameDirectorySize");
                /* Metadata JSON roundtrip + GetGameList */
                const uint64_t js = galloc(st, 0x80), rdr = galloc(st, 0x100), alloc = galloc(st, 0x20), out = galloc(st, 0x40);
                call_guest_addr(st, kJsonCtor, {js, 0}, "cJSONValue::ctor");
                call_guest_addr(st, kJsonReaderCtor, {rdr}, "cJSONReader::ctor");
                call_guest_addr(st, kJsonReaderParse, {rdr, gstr(st, "{\"sc\":1}"), js, 0}, "cJSONReader::Parse");
                vcall(st, lsm, kLsmSetActiveMetaVt, {0xd818bb7du, js}, "SetActiveBoxMetaData");
                call_guest_addr(st, kAllocatorCtor, {alloc, 0}, "allocator::ctor");
                call_guest_addr(st, kStringCtor, {out, gstr(st, ""), alloc}, "string::ctor");
                vcall(st, lsm, kLsmGetActiveMetaVt, {0xd818bb7du, out}, "GetActiveBoxMetaData");
                vcall(st, lsm, kLsmGameListVt, {js}, "GetGameList");
                call_guest_addr(st, kStringDtor, {out}, "string::dtor");
                call_guest_addr(st, kJsonReaderDtor, {rdr}, "cJSONReader::dtor");
                call_guest_addr(st, kJsonDtor, {js}, "cJSONValue::dtor");
                /* SetBoxName / SetRegionName */
                const uint64_t nm = galloc(st, 0x40);
                call_guest_addr(st, kStringCtor, {nm, gstr(st, "open-sc-test"), alloc}, "string::ctor(name)");
                if (g_run.city_box_id) vcall(st, lsm, kLsmSetBoxNameVt, {uint32_t(gid), g_run.city_box_id, nm}, "SetBoxName");
                vcall(st, lsm, kLsmSetRegionNameVt, {uint32_t(gid), nm}, "SetRegionName");
                call_guest_addr(st, kStringDtor, {nm}, "string::dtor(name)");
                /* CommitGame + CopyGame + DeleteGame */
                const uint64_t gm = call_guest_addr(st, kGameManager, {}, "GB::GameManager");
                if (gm) vcall(st, gm, kGmCommitGameVt, {city}, "CommitGame");
                run_egc("save");
                uint64_t before_mask = 0;
                for (int32_t k = 0; k < 64; ++k)
                    if (vcall(st, lsm, kLsmGetGameVt, {uint32_t(k)}, "GetGame(before)")) before_mask |= (1ull << k);
                vcall(st, lsm, kLsmCopyGameVt, {uint32_t(grp)}, "CopyGame");
                for (int32_t k = 0; k < 64; ++k) {
                    if (!(before_mask & (1ull << k)) && vcall(st, lsm, kLsmGetGameVt, {uint32_t(k)}, "GetGame(after)")) {
                        vcall(st, lsm, kLsmDeleteGameVt, {uint32_t(k)}, "DeleteGame");
                    }
                }
                ++gp.debug_cmds_ok;
            }
            break;
        }
        default:
            break;
        }
        return;
    }

    /* Fase A (deep: 1 layer/frame para sobrar tempo para arrastes e ciclo dia/noite) */
    const uint64_t layer_stride = is_deep ? 1 : 2;
    if (do_layers && gp.layer_cursor < gp.num_layers && (dt_frame % layer_stride == 0)) {
        const uint64_t lm = vcall(st, ui, kUiLayerManagerVt, {}, "cGameUI::LayerManager");
        if (lm) {
            if (gp.active_layer >= 0) {
                call_guest_addr(st, kLayerToggle, {lm, uint64_t(gp.active_layer), 0}, "ToggleLayer(off)");
                gp.active_layer = -1;
            }
            const int32_t li = int32_t(gp.layer_cursor++);
            call_guest_addr(st, kLayerToggle, {lm, uint64_t(li), 1}, "ToggleLayer(on)");
            gp.active_layer = li;
            ++gp.layers_toggled;
        }
        if (gp.units_inspected < 8) {
            const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "NumUnitSlots"));
            for (uint32_t s = gp.units_inspected * 5; s < nslots; ++s) {
                if (call_guest_addr(st, ga::kEgUnitIsValid, {city, s}, "UnitIsValid") & 0xFF) {
                    vcall(st, ui, kUiSetUnitUnderMouseVt, {s}, "SetUnitUnderMouse");
                    vcall(st, ui, kUiSetRolloverUnitVt, {s}, "SetRolloverUnit");
                    vcall(st, ui, kUiSetSelectedUnitVt, {s}, "SetSelectedUnit");
                    ++gp.units_inspected;
                    break;
                }
            }
        }
        if (gp.camera_ops < 4) {
            /* ExecuteZoomCamera / ExecuteRotateCamera / ExecuteRotateCameraStop recebem só (char* cmdStr) em rdi */
            const char *cam_arg = (gp.camera_ops % 2 == 0) ? "t" : "f";
            call_guest_addr(st, kExecZoomCamera, {gstr(st, cam_arg)}, "ExecuteZoomCamera");
            call_guest_addr(st, kExecRotateCamera, {gstr(st, cam_arg)}, "ExecuteRotateCamera");
            call_guest_addr(st, kExecRotateStop, {gstr(st, cam_arg)}, "ExecuteRotateCameraStop");
            ++gp.camera_ops;
        }
        return;
    }
    if (do_layers && gp.active_layer >= 0 && gp.layer_cursor >= gp.num_layers) {
        const uint64_t lm = vcall(st, ui, kUiLayerManagerVt, {}, "cGameUI::LayerManager");
        if (lm) call_guest_addr(st, kLayerToggle, {lm, uint64_t(gp.active_layer), 0}, "ToggleLayer(off-last)");
        gp.active_layer = -1;
    }

    /* Fase B: ativa cada ferramenta; no modo deep faz arraste real de mouse (rua/zona/plop/bulldoze) */
    if (do_tools && (!do_layers || gp.layer_cursor >= gp.num_layers) && gp.tool_cursor < gp.unique_tool_indices.size()) {
        if (!is_deep) {
            if (gp.active_tool < 0) {
                const int32_t ti = gp.unique_tool_indices[gp.tool_cursor];
                vcall(st, ui, kUiActivateToolVt, {uint64_t(ti)}, "UIActivateTool");
                gp.active_tool = ti;
            } else if (dt_frame % 3 == 1) {
                vcall(st, ui, kUiLeftClickVt, {}, "OnLeftMouseClick");
                vcall(st, ui, kUiLeftDoubleClickVt, {}, "OnLeftMouseDoubleClick");
            } else if (dt_frame % 3 == 2) {
                vcall(st, ui, kUiEscapeKeyVt, {}, "HandleEscapeKey");
                vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool");
                gp.active_tool = -1;
                ++gp.tool_cursor;
                ++gp.tools_exercised;
            }
            return;
        }
        const int32_t ti = gp.unique_tool_indices[gp.tool_cursor];
        const uint64_t vp = gp.unique_tool_vptrs[gp.tool_cursor];
        const uint64_t vp_road = st.host(kVtblToolPathPlacer + 0x10);
        const int32_t ox = int32_t((gp.tool_cursor % 5) * 45);
        const int32_t oy = int32_t(((gp.tool_cursor / 5) % 4) * 35);
        const int32_t x0 = 420 + ox, y0 = 280 + oy;
        const int32_t x1 = 760 + ox, y1 = 420 + oy;
        switch (gp.tool_substep++) {
        case 0:
            vcall(st, ui, kUiActivateToolVt, {uint64_t(ti)}, "UIActivateTool(deep)");
            gp.active_tool = ti;
            if (vp == vp_road) {
                const char *modes[5] = {"0", "1", "2", "3", "4"};
                call_guest_addr(st, kExecRoadDrawType, {ui, gstr(st, modes[gp.road_draw_mode % 5])}, "ExecuteRoadDrawType");
                ++gp.road_draw_mode;
            }
            send_mouse_move(st, gp, x0, y0);
            break;
        case 1:
            send_mouse_button(st, gp, 0, true, x0, y0);
            break;
        case 2:
            send_mouse_move(st, gp, x0 + (x1 - x0) / 3, y0 + (y1 - y0) / 3);
            break;
        case 3:
            send_mouse_move(st, gp, x0 + 2 * (x1 - x0) / 3, y0 + 2 * (y1 - y0) / 3);
            break;
        case 4:
            send_mouse_move(st, gp, x1, y1);
            break;
        case 5:
            send_mouse_button(st, gp, 0, false, x1, y1);
            vcall(st, ui, kUiLeftClickVt, {}, "OnLeftMouseClick(deep)");
            break;
        case 6:
            /* 2º clique no ponto final (confirma estradas em arco/curva e plops) */
            send_mouse_button(st, gp, 0, true, x1, y1);
            send_mouse_button(st, gp, 0, false, x1, y1);
            vcall(st, ui, kUiLeftDoubleClickVt, {}, "OnLeftMouseDoubleClick(deep)");
            break;
        default:
            vcall(st, ui, kUiEscapeKeyVt, {}, "HandleEscapeKey(deep)");
            vcall(st, ui, kUiDeactivateToolVt, {1}, "UIDeactivateTool(deep)");
            gp.active_tool = -1;
            gp.tool_substep = 0;
            ++gp.tool_cursor;
            ++gp.tools_exercised;
            break;
        }
        return;
    }

    /* Fase B2 (deep): avança 400 SimTicks em passos de 20 para cruzar ciclo dia → noite (SCGraphicsLights/Pedestrians/Zombies) */
    if (is_deep && gp.sim_boost_steps < 20) {
        vcall(st, city, vt::kEgUpdateBySimTicks, {20}, "cEcoGame::UpdateBySimTicks(deep_night)");
        gp.extra_simticks += 20;
        ++gp.sim_boost_steps;
        return;
    }

    /* Fase C: dispara cada tipo distinto de desastre sobre unidades reais da cidade (um de cada vez, destruindo o anterior após 30 frames) */
    if (do_disasters && (!do_tools || gp.tool_cursor >= gp.unique_tool_indices.size())) {
        if (gp.active_disaster_slot >= 0 && frame >= gp.active_disaster_frame + 30) {
            if (call_guest_addr(st, ga::kEgUnitIsValid, {city, uint64_t(gp.active_disaster_slot)}, "UnitIsValid(disaster)") & 0xFF) {
                const uint64_t ref_val = vcall(st, city, vt::kEgRefFromUnitSlot, {uint64_t(gp.active_disaster_slot)}, "RefFromUnitSlot");
                const uint64_t ref_buf = galloc(st, 16);
                gstore<uint64_t>(ref_buf, ref_val);
                vcall(st, city, vt::kEgDestroyUnitRef, {ref_buf}, "DestroyUnit(disaster)");
            }
            gp.active_disaster_slot = -1;
        }
        if (gp.active_disaster_slot < 0 && gp.disaster_cursor < gp.disaster_entries.size() && (dt_frame % 4 == 0)) {
            const auto [dtype, entry_idx] = gp.disaster_entries[gp.disaster_cursor++];
            const uint32_t nslots = uint32_t(vcall(st, city, vt::kEgNumUnitSlots, {}, "NumUnitSlots"));
            uint64_t xf_buf = galloc(st, ga::kSPTransformSize);
            bool have_xf = false;
            const uint32_t start_slot = nslots ? uint32_t((gp.disaster_cursor * 7) % nslots) : 0;
            for (uint32_t off = 0; off < nslots; ++off) {
                const uint32_t s = (start_slot + off) % nslots;
                if (call_guest_addr(st, ga::kEgUnitIsValid, {city, s}, "UnitIsValid") & 0xFF) {
                    const uint64_t u = call_guest_addr(st, ga::kEgUnitFromSlot, {city, s}, "UnitFromSlot");
                    if (u) {
                        std::memcpy(gptr(xf_buf), gptr(u + ga::kEcoUnitTransformOff), ga::kSPTransformSize);
                        have_xf = true;
                        break;
                    }
                }
            }
            if (have_xf) {
                /* desloca um pouco a posição X/Z para cada desastre cair em terreno distinto */
                const float x0 = gload<float>(xf_buf + 4) + float(gp.disaster_cursor) * 16.0f;
                const float z0 = gload<float>(xf_buf + 12) + float(gp.disaster_cursor) * 16.0f;
                gstore<float>(xf_buf + 4, x0);
                gstore<float>(xf_buf + 12, z0);
                const int32_t slot = (dtype == 1)
                    ? int32_t(vcall(st, city, vt::kEgCreateUnitId, {uint32_t(entry_idx), xf_buf, 0}, "CreateUnit(id, disaster)"))
                    : int32_t(call_guest_addr(st, ga::kEgCreateUnitIdx, {city, uint64_t(entry_idx), xf_buf, 0}, "CreateUnit(idx, disaster)"));
                log(st, "scgame gameplay frame %" PRIu64 ": disaster kind=%d id=0x%x -> slot=%d", frame, dtype, uint32_t(entry_idx), slot);
                if (slot >= 0) {
                    ++gp.disasters_spawned;
                    gp.active_disaster_slot = slot;
                    gp.active_disaster_frame = frame;
                }
            }
        }
    }
}

/* _CGLFlushDrawable do jogo (fim de cSimCityApp::Draw): relógio D9, carga da cidade e checkpoints.
 * arm64: ctx == &st.ctx (CpuCtx da thread; pilha host separada) → chamadas guest abaixo de ctx->rsp.
 * oráculo: ctx = CpuCtx do quadro da ponte, NA pilha guest → as chamadas usam um CpuCtx (st.ctx
 * temporário) com rsp kSafeGap abaixo do quadro host atual (o nativo roda ali, sem reentrada). */
inline void flush(CpuCtx *ctx) {
    State &st = *g_run.st;
    g_flush_count.fetch_add(1, std::memory_order_relaxed);
    if (!pthread_equal(pthread_self(), g_run.main_thread)) { /* troca de buffer fora da thread principal: só conta */
        ++g_run.foreign_thread_flushes;
        g_run.real_flush(ctx);
        return;
    }
    const uint64_t f = ++g_run.flushes;
    if (st.opt.deterministic) sc_shims_det_advance_clock(kFrameNs);
    const uint32_t every = st.opt.checkpoint_every;
    const bool want_load = !g_run.city_requested && f >= std::max<uint32_t>(1, st.opt.load_after_frames);
    const bool want_gp = !st.opt.gameplay_script.empty() && g_run.city_requested;
    const bool want_ckpt = (every && f % every == 0) || f == st.opt.frames;
    if (!g_run.in_checkpoint && (want_load || want_gp || want_ckpt)) {
        g_run.in_checkpoint = true;
        char prev[sizeof g_progress];
        std::memcpy(prev, g_progress, sizeof prev);
        const bool same = ctx == &st.ctx;
        const CpuCtx keep_ctx = *ctx;
        const CpuCtx keep_st = st.ctx;
        if (!same) {
            st.ctx = *ctx;
            st.ctx.rsp = (reinterpret_cast<uint64_t>(__builtin_frame_address(0)) - kSafeGap) & ~uint64_t(15);
        }
        if (want_load) {
            g_run.city_requested = true;
            g_run.city_status = load_city(st);
            fact(st, "scgame.city_request", fmt("frame=%" PRIu64 " %s", f, g_run.city_status.c_str()));
        }
        if (want_gp) gameplay_step(st, f);
        if (want_ckpt) checkpoint(st, f);
        st.ctx = keep_st;
        *ctx = keep_ctx;
        std::memcpy(g_progress, prev, sizeof prev);
        g_run.in_checkpoint = false;
    }
    g_run.real_flush(ctx);
}
/* Correção headless do HAL de áudio (achado do C3; é a causa do SIGSEGV de `sc_simcity --no-audio`):
 * CAkSink::ProbeUserSpeakerSetup (0x1004fa200) pede kAudioDevicePropertyPreferredChannelLayout ('srnd'),
 * faz alloca do tamanho devolvido por AudioObjectGetPropertyDataSize e lê o AudioChannelLayout. O shim
 * headless (sc_shims_platform.cpp) não conhece 'srnd': devolve 4 B de zeros, a tag 0 manda o Wwise ler
 * mNumberChannelDescriptions (+8) de PILHA NÃO INICIALIZADA e varrer descrições de 20 B até sair da
 * pilha guest (EXC_BAD_ACCESS no fim da ScVirtualStack). Valor real nos dois lados ≠ garantido → também
 * seria divergência arm64×oráculo. Aqui: o mesmo AudioChannelLayout do shim SDL3 (32 B, tag estéreo
 * kAudioChannelLayoutTag_Stereo 0x650002, 0 descrições) → máscara 0x3; demais seletores → shim original. */
inline constexpr uint32_t kSelSrnd = 0x73726e64u; /* 'srnd' */
inline constexpr uint32_t kChannelLayoutTagStereo = 0x650002u;
inline ScFn g_real_aopds = nullptr, g_real_aopd = nullptr;
inline std::atomic<uint64_t> g_srnd_fixed{0};
inline bool is_srnd(const CpuCtx *ctx) { return ctx->rsi && gload<uint32_t>(ctx->rsi) == kSelSrnd; }
inline void audio_get_size(CpuCtx *ctx) {
    if (!is_srnd(ctx)) return g_real_aopds(ctx);
    if (ctx->r8) gstore<uint32_t>(ctx->r8, 32);
    g_srnd_fixed.fetch_add(1, std::memory_order_relaxed);
    ctx->rax = 0;
    ctx->rsp += 8;
}
inline void audio_get_data(CpuCtx *ctx) {
    if (!is_srnd(ctx)) return g_real_aopd(ctx);
    const uint64_t io = ctx->r8, out = ctx->r9;
    if (io) {
        const uint32_t n = std::min<uint32_t>(gload<uint32_t>(io), 32);
        if (out && n) {
            std::memset(gptr(out), 0, n);
            if (n >= 4) gstore<uint32_t>(out, kChannelLayoutTagStereo);
        }
        gstore<uint32_t>(io, n);
    }
    g_srnd_fixed.fetch_add(1, std::memory_order_relaxed);
    ctx->rax = 0;
    ctx->rsp += 8;
}
} // namespace scg

inline void scgame_wrap_imports(State &st) {
    std::string err;
    /* só os imports de função (slots [0, function_imports)); os slots de dlsym ficam como estão */
    const uint32_t nfunc = std::min<uint32_t>(st.loader->stats().function_imports, st.rt->import_slot_count());
    for (uint32_t slot = 0; slot < nfunc; ++slot) {
        const std::string n = st.rt->import_slot_name(slot);
        ScFn real = st.rt->import_shim(slot);
        if (!real) continue;
        if (n == "_AudioObjectGetPropertyDataSize") scg::g_real_aopds = real, real = scg::audio_get_size;
        if (n == "_AudioObjectGetPropertyData") scg::g_real_aopd = real, real = scg::audio_get_data;
        if (n == "_CGLFlushDrawable") {
            scg::g_run.real_flush = real;
            if (!st.rt->register_import(std::string_view(n), scg::flush, &err)) die(st, "scgame: _CGLFlushDrawable: " + err);
            continue;
        }
        if (!scg::is_gl(n) && !scg::is_audio(n)) continue;
        if (scg::g_ncounted >= scg::kMaxCounted) die(st, "scgame: imports GL/áudio demais para os contadores");
        const size_t i = scg::g_ncounted++;
        scg::g_real[i] = real;
        scg::g_name[i] = n;
        if (!st.rt->register_import(std::string_view(n), scg::kCounted[i], &err)) die(st, "scgame: " + n + ": " + err);
    }
    if (!scg::g_run.real_flush) die(st, "scgame: shim de _CGLFlushDrawable não encontrado");
    if (!scg::g_real_aopds || !scg::g_real_aopd) die(st, "scgame: shims de AudioObjectGetPropertyData* não encontrados");
    size_t ngl = 0, nau = 0;
    for (size_t i = 0; i < scg::g_ncounted; ++i) (scg::is_audio(scg::g_name[i]) ? nau : ngl)++;
    fact(st, "scgame.wrapped_imports", fmt("gl=%zu audio=%zu +_CGLFlushDrawable", ngl, nau));
}

inline std::string abs_path(const std::string &p) {
    char buf[PATH_MAX];
    if (::realpath(p.c_str(), buf)) return buf;
    if (!p.empty() && p[0] == '/') return p;
    char cwd[PATH_MAX];
    return std::string(::getcwd(cwd, sizeof cwd) ? cwd : ".") + "/" + p;
}

inline std::string shq(const std::string &s) {
    std::string r = "'";
    for (char c : s) r += c == '\'' ? std::string("'\\''") : std::string(1, c);
    return r + "'";
}

/* Antes do setup: recria o bundle-sombra em --scgame-dir e aponta HOME/TMPDIR/_NSGetExecutablePath. */
inline void scgame_prepare(State &st) {
    Options &o = st.opt;
    if (o.city.empty()) die(st, "--stage scgame precisa de --city <SimCityData/Cities/city_*.egb>");
    std::string city = o.city;
    if (city[0] != '/') {
        struct stat sb;
        const std::string in_data = o.data_dir + "/" + city;
        city = ::stat(in_data.c_str(), &sb) == 0 ? in_data : city;
    }
    o.city = abs_path(city);
    if (!ensure_dir(checkpoint_dir(st))) die(st, "não consegui criar " + checkpoint_dir(st));
    if (o.scgame_dir.empty()) o.scgame_dir = checkpoint_dir(st) + "/scgame_ud";
    if (!ensure_dir(o.scgame_dir)) die(st, "não consegui criar " + o.scgame_dir);
    const std::string w = abs_path(o.scgame_dir);
    o.scgame_dir = w;
    const std::string marker = w + "/.sc_scgame_workdir";
    struct stat sb;
    /* recria: só apaga um diretório marcado por nós (ou vazio) */
    {
        const bool marked = ::stat(marker.c_str(), &sb) == 0;
        const std::string ls = "/bin/ls -A " + shq(w) + " | /usr/bin/head -1";
        FILE *p = ::popen(ls.c_str(), "r");
        char first[256] = {0};
        const bool empty = p && !std::fgets(first, sizeof first, p);
        if (p) ::pclose(p);
        if (!marked && !empty) die(st, "--scgame-dir " + w + " não está vazio nem tem .sc_scgame_workdir (recuso apagar)");
        if (marked && std::system(("/bin/rm -rf " + shq(w) + " && /bin/mkdir -p " + shq(w)).c_str()) != 0)
            die(st, "não consegui recriar " + w);
        if (FILE *f = std::fopen(marker.c_str(), "w")) std::fclose(f);
    }
    const std::string app = w + "/SimCity.app/Contents";
    if (!ensure_dir(app + "/MacOS") || !ensure_dir(app + "/Resources")) die(st, "bundle-sombra: mkdir");
    if (::symlink(abs_path(o.bin).c_str(), (app + "/MacOS/SimCitysub").c_str()) != 0 ||
        ::symlink(abs_path(o.data_dir).c_str(), (app + "/Resources/SimCityData").c_str()) != 0)
        die(st, std::string("bundle-sombra: symlink: ") + std::strerror(errno));
    const std::string ud = app + "/Resources/SimCityUserData";
    if (std::system(("/bin/cp -cR " + shq(o.user_data_dir) + " " + shq(ud) + " 2>/dev/null || /bin/cp -R " + shq(o.user_data_dir) +
                     " " + shq(ud)).c_str()) != 0)
        die(st, "não consegui clonar " + o.user_data_dir);
    const std::string appdata = w + "/ApplicationSupport/SimCity";
    if (!ensure_dir(appdata + "/EcoGame") || !ensure_dir(appdata + "/Preferences") || !ensure_dir(w + "/tmp") ||
        !ensure_dir(w + "/home/Documents"))
        die(st, "bundle-sombra: mkdir AppData");
    /* scripts GlassBox (GB::InitGameVersions lê os .package de <AppData>/EcoGame; o updater online não roda) */
    if (std::system(("for f in " + shq(ud + "/EcoGame") + "/*.package; do /bin/cp -c \"$f\" " + shq(appdata + "/EcoGame/") +
                     " 2>/dev/null || /bin/cp \"$f\" " + shq(appdata + "/EcoGame/") + "; done").c_str()) != 0)
        die(st, "não consegui semear os scripts GlassBox");
    /* sem teto de frame (cSimCityApp::PreInputTick dormiria AppProperties[0x2c] ms por frame) e sem vsync */
    if (FILE *f = std::fopen((appdata + "/Preferences/Preferences.prop").c_str(), "w")) {
        std::fputs("OptionFramerateCap 0\nOptionVsync 0\n", f);
        std::fclose(f);
    }
    ::setenv("HOME", (w + "/home").c_str(), 1);
    ::setenv("TMPDIR", (w + "/tmp/").c_str(), 1);
    o.exe_path = app + "/MacOS/SimCitysub";

    ScManualSdl3Config mc;
    mc.app_data_dir = appdata + "/";
    mc.temp_dir = w + "/tmp/";
    mc.data_dir = abs_path(o.data_dir);
    mc.width = 1280;
    mc.height = 720;
    mc.hidden = true;
    mc.overlay = false;
    mc.max_frames = o.frames;
    /* a cidade é pedida pelo harness (scg::load_city), não por mc.auto_load_city: ver scg::load_city */
    mc.verbose = o.verbose;
    sc_manual_sdl3_configure(mc);
}

inline void stage_scgame(State &st) {
    const Options &o = st.opt;
    const auto t0 = std::chrono::steady_clock::now();
    set_progress("estágio scgame");
    check_entry(st, scg::kMain, "_main");
    check_entry(st, ga::kEcoGameWriteInternal, "GB::cEcoGame::WriteInternal");
    std::string city_hex;
    uint64_t city_size = 0;
    if (!file_sha256(o.city, &city_hex, &city_size)) die(st, "não consegui ler --city " + o.city);
    fact(st, "scgame.city", o.city.substr(o.city.find_last_of('/') + 1));
    fact(st, "scgame.city_sha256", city_hex);
    fact(st, "scgame.frames", fmt("%u (checkpoint a cada %u trocas de buffer; cidade pedida no frame %u)", o.frames, o.checkpoint_every,
                                   o.load_after_frames));
    scg::g_run.st = &st;
    scg::g_run.main_thread = pthread_self();
    /* argv = { executável-sombra } na memória guest */
    const uint64_t gargv = galloc(st, 16);
    gstore<uint64_t>(gargv, gstr(st, o.exe_path));
    set_progress("_main (EAMain → cSimCityApp::Init/Run/Shutdown, Canvas headless)");
    const uint64_t rc = call_guest_addr(st, scg::kMain, {1, gargv}, "_main");
    const double main_ms = ms_since(t0);
    const ScManualSdl3Stats s = sc_manual_sdl3_stats();
    fact(st, "scgame.main_rc", fmt("%d", int(int32_t(rc))));
    fact(st, "scgame.canvas", fmt("initialized=%d ticks=%" PRIu64 " render_events=%" PRIu64 " canvas_events=%" PRIu64 " tick_calls=%" PRIu64
                                  " quit=%d reason=%s",
                                  s.canvas_initialized, s.ticks, s.render_events, s.canvas_events, s.canvas_tick_calls, s.quit_requested,
                                  s.quit_reason.c_str()));
    fact(st, "scgame.game_swaps", fmt("%" PRIu64 " (fora da thread principal: %" PRIu64 ")", scg::g_run.flushes, scg::g_run.foreign_thread_flushes));
    fact(st, "scgame.city_load", scg::g_run.city_status);
    fact(st, "scgame.city_ready_frame", fmt("%" PRId64, scg::g_run.city_ready_flush));
    fact(st, "scgame.checkpoints", fmt("%u (com cidade ativa: %u)", scg::g_run.checkpoints, scg::g_run.city_checkpoints));
    if (!o.gameplay_script.empty()) {
        const auto &gp = scg::g_run.gp;
        fact(st, "scgame.gameplay.summary",
             fmt("mode=%s layers_toggled=%u/%u tools_exercised=%u/%zu mouse_events=%u extra_simticks=%u disasters_spawned=%u/%zu units_inspected=%u camera_ops=%u debug_cmds=%u",
                 o.gameplay_script.c_str(), gp.layers_toggled, gp.num_layers, gp.tools_exercised, gp.unique_tool_indices.size(),
                 gp.mouse_events_sent, gp.extra_simticks, gp.disasters_spawned, gp.disaster_entries.size(), gp.units_inspected, gp.camera_ops, gp.debug_cmds_ok));
    }
    fact(st, "scgame.webview_calls", fmt("%" PRIu64, s.webview_calls));
    fact(st, "scgame.audio_hal_srnd_fixed", fmt("%" PRIu64, scg::g_srnd_fixed.load()));
    log(st, "scgame.counters (telemetria, não determinística) %s", scg::counters_summary().c_str());
    {
        uint64_t gl = scg::g_flush_count.load(), draws = 0, audio = 0;
        for (size_t i = 0; i < scg::g_ncounted; ++i) {
            const uint64_t c = scg::g_count[i].load();
            if (scg::is_audio(scg::g_name[i])) audio += c;
            else gl += c, draws += scg::g_name[i].rfind("_glDraw", 0) == 0 ? c : 0;
        }
        perf(st, "scgame_gl_calls", double(gl));
        perf(st, "scgame_gl_draws", double(draws));
        perf(st, "scgame_audio_calls", double(audio));
    }
    if (o.deterministic) fact(st, "scgame.det_clock_ns", fmt("%" PRIu64, sc_shims_det_clock_peek()));
    fact(st, "scgame.final.mxcsr_control", fmt("0x%04X", st.ctx.mxcsr & 0xFFC0u));
    perf(st, "scgame_main_ms", main_ms);
    if (scg::g_run.flushes) perf(st, "scgame_ms_por_frame", main_ms / double(scg::g_run.flushes));
}

/* ---- saída (--out-dir) ------------------------------------------------------------------------------ */
inline std::string json_escape(const std::string &s) {
    std::string r;
    for (char c : s) {
        if (c == '"' || c == '\\') r.push_back('\\'), r.push_back(c);
        else if (static_cast<unsigned char>(c) < 0x20) r += fmt("\\u%04x", unsigned(static_cast<unsigned char>(c)));
        else r.push_back(c);
    }
    return r;
}

inline void write_outputs(State &st) {
    if (st.opt.out_dir.empty()) return;
    if (!ensure_dir(st.opt.out_dir)) die(st, "não consegui criar " + st.opt.out_dir);
    const std::string base = st.opt.out_dir + "/" + st.be->tool;
    if (FILE *f = std::fopen((base + "_summary.tsv").c_str(), "w")) {
        std::fprintf(f, "key\tvalue\n");
        for (auto &[k, v] : st.summary) std::fprintf(f, "%s\t%s\n", k.c_str(), v.c_str());
        for (auto &[k, v] : st.perf) std::fprintf(f, "perf.%s\t%s\n", k.c_str(), v.c_str());
        std::fclose(f);
    }
    if (!st.checkpoints.empty()) {
        if (FILE *f = std::fopen((base + "_checkpoints.tsv").c_str(), "w")) {
            std::fprintf(f, "tick\tsimticks\tbytes\tsha256\tfile\n");
            for (auto &c : st.checkpoints)
                std::fprintf(f, "%s\t%s\t%s\t%s\t%s\n", c[0].c_str(), c[1].c_str(), c[2].c_str(), c[3].c_str(), c[4].c_str());
            std::fclose(f);
        }
    }
    if (FILE *f = std::fopen((base + "_summary.json").c_str(), "w")) {
        std::fprintf(f, "{\n  \"tool\": \"%s\",\n  \"arch\": \"%s\",\n  \"stage\": \"%s\",\n  \"deterministic\": %s,\n"
                        "  \"mxcsr\": \"0x%04X\",\n  \"facts\": {",
                     st.be->tool, st.be->arch, stage_name(st.opt.stage), st.opt.deterministic ? "true" : "false", st.opt.mxcsr);
        for (size_t i = 0; i < st.summary.size(); ++i)
            std::fprintf(f, "%s\n    \"%s\": \"%s\"", i ? "," : "", json_escape(st.summary[i].first).c_str(),
                         json_escape(st.summary[i].second).c_str());
        std::fprintf(f, "\n  },\n  \"perf\": {");
        for (size_t i = 0; i < st.perf.size(); ++i)
            std::fprintf(f, "%s\n    \"%s\": %s", i ? "," : "", json_escape(st.perf[i].first).c_str(), st.perf[i].second.c_str());
        std::fprintf(f, "\n  }\n}\n");
        std::fclose(f);
    }
}

/* ---- main comum -------------------------------------------------------------------------------------- */
inline int run_main(int argc, char **argv, const Backend &be) {
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    g_tool = be.tool;
    auto st = std::make_unique<State>();
    st->be = &be;
    std::string err;
    bool help = false;
    if (!parse_options(argc, argv, &st->opt, &err, &help)) {
        std::fprintf(stderr, "%s: %s\n", be.tool, err.c_str());
        usage(be.tool);
        return 2;
    }
    if (help) {
        usage(be.tool);
        return 0;
    }
    install_signal_handlers();
    const Options &o = st->opt;
    log(*st, "%s (%s), stage %s", be.tool, be.arch, stage_name(st->opt.stage));
    fact(*st, "stage", stage_name(o.stage));
    fact(*st, "deterministic", o.deterministic ? "sim (imagem 0x8000000000, arena 0x8100000000, pilha 0x8200000000, 1 CPU)" : "não");
    fact(*st, "mxcsr", fmt("0x%04X", o.mxcsr));
    fact(*st, "arena_mb", fmt("%u", o.arena_mb));

    if (o.stage == Stage::Scgame) scgame_prepare(*st);
    setup(*st);
    if (o.stage == Stage::Dbpf) {
        st->ctx.mxcsr = o.mxcsr;
        stage_dbpf(*st);
    }
    if (o.stage == Stage::Ecogame) {
        st->ctx.mxcsr = o.mxcsr;
        stage_ecogame(*st);
    }
    if (o.stage == Stage::Scgame) {
        st->ctx.mxcsr = o.mxcsr;
        stage_scgame(*st);
    }
    if (be.report) be.report(*st);
    write_outputs(*st);
    if (!st->tmp_dir.empty()) { /* só diretórios vazios: rascunho do usuário + o temporário */
        ::rmdir((st->tmp_dir + "/user").c_str());
        ::rmdir(st->tmp_dir.c_str());
    }
    fact(*st, "result", "ok");
    std::fflush(stdout);
    sc_cov_dump(); /* variante SC_COV=ON (runtime/src/sc_cov.cpp); no build normal é o fraco vazio */
    /* Sem destrutores: threads guest (jobs) podem continuar vivas; os atexit guest não rodam. */
    std::_Exit(0);
}

} // namespace schh

#endif /* SC_HEADLESS_COMMON_H */
