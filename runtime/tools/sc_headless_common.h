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
 *   sc_headless --stage init|dbpf|ecogame [--bin SimCitysub] [--fixups out/phase1/fixups.bin]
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
 * Os estágios não são cumulativos além do init: `dbpf` = init + varredura do pacote; `ecogame` =
 * init + boot GlassBox (o pacote é aberto pelo próprio SP::SetupResources).
 */
#ifndef SC_HEADLESS_COMMON_H
#define SC_HEADLESS_COMMON_H

#include <sys/stat.h>
#include <unistd.h>

#include <algorithm>
#include <array>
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
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_runtime.h"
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
enum class Stage : int { Init = 0, Dbpf = 1, Ecogame = 2 };

inline const char *stage_name(Stage s) {
    switch (s) {
    case Stage::Init: return "init";
    case Stage::Dbpf: return "dbpf";
    case Stage::Ecogame: return "ecogame";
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
    bool deterministic = false;
    bool skip_setup_resources = false;
    bool verbose = false;
    bool quiet = false;
    Stage stage = Stage::Init;
};

inline void usage(const char *tool) {
    std::fprintf(stderr,
                 "uso: %s [--stage init|dbpf|ecogame] [--bin SimCitysub] [--fixups fixups.bin]\n"
                 "        [--data-dir SimCityData] [--user-data-dir SimCityUserData] [--package x.package]\n"
                 "        [--city x.egb|ref-city.save]\n"
                 "        [--ticks N=1000] [--checkpoint-every K=100] [--mxcsr 0x1F80|0x9F80] [--deterministic]\n"
                 "        [--out-dir dir] [--max-records N] [--arena-mb MB=2048] [--skip-setup-resources] [--verbose] [--quiet]\n"
                 "        [--script-actions] [--checkpoint-prefix NAME=checkpoint] [--tick-offset N=0]\n",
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
            else {
                *err = "--stage desconhecido: " + s + " (init|dbpf|ecogame)";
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

/* ---- setup: imagem + 889 imports + shims + alocador guest + 374 __mod_init_func ----------------- */
inline void setup(State &st) {
    const Options &o = st.opt;
    auto t0 = std::chrono::steady_clock::now();

    st.cfg.deterministic = o.deterministic;
    st.cfg.arena_hint = o.deterministic ? kArenaHint : 0;
    st.cfg.arena_size = uint64_t(o.arena_mb) << 20;
    st.cfg.cpu_count = 1; /* pré-condição da Fase 3: 1 worker (SP::cJobManager) */
    st.cfg.executable_path = o.bin.c_str();
    st.cfg.quiet = o.quiet;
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
    st.rt->install();
    if (st.be->after_install) {
        set_progress("after_install (%s)", st.be->arch);
        if (!st.be->after_install(st, &err)) die(st, "after_install: " + err);
    }

    set_progress("ScVirtualStack::create");
    st.stack = ScVirtualStack::create(ScVirtualStack::kDefaultSize, o.deterministic ? kStackHint : 0, &err);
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

    setup(*st);
    if (o.stage == Stage::Dbpf) {
        st->ctx.mxcsr = o.mxcsr;
        stage_dbpf(*st);
    }
    if (o.stage == Stage::Ecogame) {
        st->ctx.mxcsr = o.mxcsr;
        stage_ecogame(*st);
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
