# Projeto `sc` — Recompilação Estática Determinística e Migração Incremental de SimCity (2013)

> **Propósito deste documento:** consolidar os dados empíricos do binário macOS (Aspyr, `x86_64`) de *SimCity: Complete Edition* e fixar o plano técnico, com **todas as decisões de arquitetura fechadas**, antes de escrever código em escala.

---

## 0. Escopo e Modelo de Ameaça (vale para revisões)

**Dentro do escopo (o que este plano precisa acertar):**
1. Recompilar estaticamente `SimCitysub` (`x86_64`) para C++ compilável nativamente em `arm64` (macOS Apple Silicon, alvo primário) e `x86_64` (Linux/Windows, alvo secundário).
2. Gerar a árvore de `.cpp` espelhando os `.cpp` originais, com `overrides.toml` para trocar função por função por C++ manual.
3. Runtime mínimo (shims, memória, threads, exceções) até rodar headless (GlassBox) e depois com janela (SDL3 + OpenGL).
4. Ferramentas de análise/geração e o harness de validação diferencial que garante que a tradução é fiel.

**Fora do escopo (não bloqueia o plano; vira nota):** novas features de jogo, multiplayer/servidores, mods, reimplementação clean-room, UI nova (só o stub), distribuição/empacotamento, parecer jurídico.

**Modelo de ameaça — o que conta como falha do plano:**
- **Bug silencioso de tradução** (flags, ordem de memória, ABI, UB do C++ gerado) que passa nos gates e corrompe estado.
- **Decisão que trava uma fase** (ex.: endereço impossível de mapear, construção sem solução de callback/exceção).
- **Gate não mensurável** ou sem consequência fixa.
- **Afirmação factual errada** sobre o binário que muda uma decisão.
- **Não determinismo** do gerador (mesma entrada → saída diferente).

Limite de tamanho deste documento: **≤ 450 linhas**.

---

## 1. Visão e Filosofia do Projeto

Ecossistema **determinístico** que não redistribui nenhum binário ou asset da EA/Aspyr: o usuário roda as ferramentas sobre a cópia que comprou. Inspirado em:

- **`N64Recomp` / `XenonRecomp` / `ReXGlue` (recompilação estática):** traduzir deterministicamente as funções `x86_64` para C++ compilado nativamente (`clang++ -O3`), sem IA no caminho da tradução.
- **`OpenRCT2` (substituição incremental):** árvore de `.cpp` espelhando o repositório original (`GlassBox`, `SimCity`, `Spark`), substituível **função por função / módulo por módulo** por C++ limpo — até chegar a mapas maiores, pathfinding corrigido e multithreading real.
- **Migração assistida com validação diferencial (pós-base):** IA (ex.: Batch API) só depois de a base determinística existir, com o código recompilado como **oráculo** em testes diferenciais automáticos.

### O que este projeto NÃO é
- **Não** é patch/crack do binário assinado da Mac App Store. O resultado é um executável nativo standalone que lê os `.package` de `SimCityData`.
- **Não** é decompilação em massa via LLM.

---

## 2. Raio-X Empírico do Binário Alvo

Extraído de `/Applications/SimCity.app` (Mac App Store — Aspyr, build de julho de 2021, Xcode 12.4 / Clang). Máquina de desenvolvimento: **Apple M1 Max**, macOS 27.

### 2.1 Binários e Assets do Bundle
| Componente | Tipo / Arquitetura | Tamanho | Observações |
|---|---|---:|---|
| `Contents/MacOS/SimCitysub` | Mach-O `x86_64` (thin), `MH_EXECUTE`, **PIE** | 47,1 MB | Executável principal (sem strip) |
| `Contents/MacOS/SimCity` | Mach-O `x86_64` | 2,6 MB | Launcher Aspyr |
| `Contents/MacOS/EAWebKit.so` | Mach-O `x86_64` dylib | 26,6 MB | Motor HTML/JS da UI (**71.172 símbolos**, via `dlopen`) |
| `Contents/MacOS/gglibsteam_api.dylib` | Mach-O `x86_64` dylib | 295 KB | Wrapper Aspyr/GameAgent |
| `Contents/Resources/SimCityData/` | `.package` (DBPF), `Config/`, `Locale/`, `Cities/` | ~2,8 GB | Assets, regras GlassBox, terrenos, áudio, UI |

### 2.2 Informações de Debug Presentes (e Ausentes)
- **Presente:** `LC_SYMTAB` completo (**707.998** entradas; **160.947** visíveis em `nm -C`; **141.361** definidos). STABS: **127.018** pares `BNSYM`/`ENSYM`, **254.036** `FUN`, **1.627** `OSO`, **4.881** `SO` (caminhos dos `.cpp`), **1.494** `SOL`, **28.413** `STSYM`, **2.564** `GSYM`. Assinaturas C++ completas e **1.996 vtables** (`__ZTV*`).
- **Ausente:** `.dSYM` e `__DWARF` (sem layouts de struct, nomes de locais ou linhas) e **RTTI**: o binário foi compilado com `-fno-rtti` — só existem 2 `type_info` (`std::exception` e `EA::ArgScript::cError`, usados por exceções). Hierarquia de classes na Fase 5 vem de vtables + nomes demangled, não de RTTI.

### 2.3 Segmentos e Seções de `SimCitysub`
- `__PAGEZERO` 4 GB; `__TEXT` em `0x100000000` (`0xf30000`); `__DATA` em `0x100f30000` (`0x2ec000`); `__LINKEDIT` em `0x10121c000`. Imagem mapeável (`__TEXT`+`__DATA`): **~18 MB**.
- `__TEXT,__text`: `0x100001bd0`, tamanho `0xdc1660` (**14,4 MB**). Também `__stubs`, `__stub_helper`, `__const`, `__cstring`, `__ustring`, `__gcc_except_tab` (263 KB), `__unwind_info` (313 KB), `__eh_frame` (243 KB).
- `__DATA`: `__data`, `__bss` (~1,99 MB), `__const`, `__got`, `__nl_symbol_ptr`, `__la_symbol_ptr`, `__mod_init_func` (**374** inicializadores), `__cfstring`, `__common` e 14 seções `__objc_*`. Sem `__thread_vars` (TLV) e sem `__mod_term_func`.

### 2.4 Relocação, Alinhamento e Fixups (medidos com parser próprio)
- `LC_DYLD_INFO_ONLY`: **35.070 rebases + 3.548 binds + 789 lazy binds + 64 weak binds = 39.471** fixups. (`dyld_info -fixups` imprime weak binds como pares com nomes errados; não serve de referência.) Como o binário é PIE, **todo ponteiro absoluto em dados está enumerado**; nenhum rebase aponta para fora de seção conhecida e não há `movabs` com endereço da imagem.
- **25.203 rebases apontam para `__text`, todos em início de função.** **3.347** slots de vtable fazem bind em `___cxa_pure_virtual`.
- `LC_FUNCTION_STARTS`: **128.474** entradas, **737 desalinhadas** de 16 B; em 23 blocos de 16 B convivem um início alinhado e um desalinhado (10 deles alvo de vtable, plugins Wwise).
- Jump tables: **768** tabelas distintas, usadas por 777 `jmp` (contagem por fluxo da Fase 0). `LC_DATA_IN_CODE` tem 545 entradas **coalescidas** (uma faixa contém várias tabelas) e **não cobre 66** tabelas dos plugins Wwise.
- Imports de **dados** (não funções): `___stack_chk_guard` (4.296 leituras), `__DefaultRuneLocale`, `___stderrp`, `_mach_task_self_`, `_NSApp`, `_kCFAllocatorDefault`, `___CFConstantStringClassReference` (56 `__cfstring`).
- Exceções: **125** funções chamam `___cxa_throw` (158 sites, todas `EA::ArgScript::cError`, capturadas em `cParser::ParseFile/ParseStream`, `cFileParser::ParseFiles`); **6.171** chamadas a `_Unwind_Resume`; `___cxa_call_unexpected` em 10 funções.
- `setjmp`/`longjmp`: `_setjmp` em 12 sites (libjpeg/libpng/gimex), `_longjmp` em 4 (`JPG_error_exit`, `my_error_exit`, FreeType) e como valor em `__data`.
- 23 instruções `mov %reg,%rsp` (alloca/VLA).
- CPU de desenvolvimento: `FEAT_LSE2=1`, `FEAT_LRCPC=1`, `FEAT_LRCPC2=1`, sem LRCPC3.

### 2.5 Distribuição das 127.018 Funções (`STABS FUN`)

#### Bibliotecas Open-Source / Middleware
| Módulo | Funções (`FUN`) | Estratégia |
|---|---:|---|
| Templates `EASTL` instanciados em `SC`/`GB`/`SP` | ~39.507 | Recompilados (código do jogo inlinado em templates) |
| `OpenSSL` (1.0.2t) | 4.765 | Recompilado; caminho de rede vira stub |
| `Wwise` (v2012.1) | 4.386 | Recompilado; saída de áudio por shim |
| `BulletPhysics` | 3.147 | Recompilado |
| `EA Open-Source` (`EAStdC`/`EAIO`/`EAThread`) | 2.043 | Recompilado |
| `UTFNetwork` + `OriginSDK` | 1.840 | Override → stubs offline |
| `RWMovie` / `VP6` | 1.427 | Recompilado; vídeo pode ser pulado por override |
| `FreeType`, `libjpeg`, `libpng`, `zlib`, `LZMA` | 1.932 | Recompilado |

> **Decisão:** tudo é recompilado por padrão (uma única via; trocar por versão open-source "parecida" teria ABI/layout diferentes). Override só para rede/Origin e fronteiras de plataforma (D8).

#### Código Proprietário EA/Maxis
| Módulo | `.cpp` | Funções | Papel |
|---|---:|---:|---|
| **GlassBox (`GBApp` + `GBLib` + `cEco*`)** | 33+ | **3.204** (+ `cEcoGame`/`cEcoBinSet`) | Simulação de agentes, regras, recursos, transporte |
| **SimCity (`SC*`)** | ~200 | **24.727** | `SCTransport`, `SCZoning`, `SCTerrain`, `SCTool`, `SCUI`, `SCGraphics`, `SCDisaster` |
| **Spark (`SP*`)** | ~130+ | **17.762** | Engine base (`cPropertyList`, render, recursos, WebView) |
| **Core `UTFKernel`/`UTFApp`** | — | ~9.343 | ResourceMan (DBPF), EAText, EAGimex, UTFFoundation |
| **Swarm** | — | ~6.044 | Partículas / VFX |
| **RenderWare 4 (`RW`)** | — | ~2.470 | OpenGL, colisão, animação |
| **UI_WebKit bridge** | — | ~2.225 | Ponte C++ ↔ `EAWebKit.so` |

> Parte de `GB::cEcoGame`/`cEcoBinSet` veio de biblioteca estática sem `SO` próprio (ex.: `0x10039a5a0 GB::cEcoGame::cEcoGame()`): o indexador mapeia por `LC_SYMTAB` + faixa de endereço, não só por `SO`.

### 2.6 Raio-X da ISA
Contagem por **varredura linear** do `__text` (inclui bytes de tabela decodificados como código: 37.455 "instruções" dentro de `LC_DATA_IN_CODE` e 22.974 "bad opcode") e, na coluna "por fluxo", a recontagem da Fase 0 (`sc-analyze audit`: descida recursiva a partir de `LC_FUNCTION_STARTS` + STABS + rebases + **landing pads da LSDA**). A coluna por fluxo é a referência dos gates.

| Métrica | Varredura linear | Medido por fluxo (Fase 0) | Impacto |
|---|---:|---:|---|
| Instruções | 3.906.211 | **3.692.006** (SC 1,19 M · GB 0,15 M · SP 0,90 M · libs 1,45 M) | — |
| Mnemônicos únicos / formas (`Code`+mem) | 284 | **207 / 673** | Escopo fechado |
| Cobertura 90/95/99/99,9% (mnemônicos) | 16 / 25 / 59 / 132 | **15 / 23 / 54 / 108** (formas: 45 / 82 / 188 / 375) | x86_64 básico + SSE |
| AVX / AVX2 | 0 | 0 | — |
| x87 | 181 | **24**, todas em `EA::StdC::ScanfLocal::VscanfCore` (`%Lf`) | Soft-f80 mínimo (D2) |
| MMX | — | **48** em 9 funções (7 no VP6/`RWMovie`, 2 em `SPGraphics`), 6 `emms` | D2 (MMX) |
| SSE / SSE2 / SSE3 / SSSE3 | — | 243.944 / 21.157 / 308 / **1** (`pshufb`) | D2 |
| `call` direto / indireto | — / 27.484 | 377.589 / **26.477** | Dispatch (D4) |
| `jmp` indireto | 3.185 | **1.006**: 777 jump table (768 tabelas, 66 fora de `LC_DATA_IN_CODE`) · 129 tail `jmp reg` · 82 tail `jmp [mem]` · 18 tail via GOT · 0 desconhecido | D4 |
| `lock`/`cmpxchg`/`xchg`/`mfence`/`pause`/`cpuid`/`rdtsc` | 19 | **0** (os 19 são bytes de dado) | Atomicidade vem de 5 imports `OSAtomic*` (485 chamadas, refcount) (D5) |
| Exceções (LSDA) | — | 7.958 funções (todas via `__unwind_info`), 40.218 call sites, 24.755 landing pads | D7 |
| `__text` atribuído | — | 100%: código 13,38 MB · tabela 65 KB · padding 981 KB · morto após noreturn de import 123 B | Gate 1(a) |
| `ldmxcsr` / `fe*env` | — | 4 `ldmxcsr` (FTZ em `rw::graphics::Device::Initialize`, `GLInitialize`, `CAkLEngine::Perform`) + `_fegetenv`/`_fesetenv` (`EA::SetFPURounding`…) | Estado de FP por thread (D2) |
| Imports (`nm -u`) | 889 | 889 | 346 libc/POSIX · 328 OpenGL · 150 Cocoa/ObjC · 43 threads/GCD · 24 C++ runtime (inclui 3 de `std::__1::basic_string`) · 8 áudio/mídia |

---

## 3. Arquitetura e Decisões Fechadas

```text
SimCitysub ──► [sc-analyze (Rust)] ──► symbols.sqlite + fixups.bin ──► [sc-recomp (Rust)] ──► src/recomp/**.cpp
                                                                            │  (overrides.toml)
                                                                            ▼
                       src/manual/**.cpp ──► [sc-runtime (C++20)] ──► executável nativo arm64/x86_64
                                                                            ▲
                [sc-oracle (C++20, x86_64 sob Rosetta 2)] + [vetores de instrução (x86_64 real)]
```

### D1 — Linguagem das ferramentas: **Rust** para analisador e gerador; **C++20** para runtime, código gerado e harness
| Componente | Linguagem | Motivo |
|---|---|---|
| `sc-analyze` (Mach-O, STABS, fixups, vtables, jump tables, CFG → SQLite + `fixups.bin`) | **Rust** | `object` crate para load commands/seções; interpretador próprio dos opcodes de rebase/bind (o `object` não os decodifica); STABS é `nlist_64` simples; `rusqlite` |
| `sc-recomp` (lifter → `.cpp`) | **Rust** | `iced-x86` é nativo em Rust e expõe, por instrução, flags lidas/escritas/zeradas/ligadas/indefinidas e operandos de memória — base do flag liveness e da cobertura de testes |
| `sc-runtime`, código emitido, `sc-oracle`, harness | **C++20** | O produto é C++; o harness linka o código gerado |
| Scripts de auditoria | **Não há** Python no pipeline | Auditorias da Fase 0 são subcomandos de `sc-analyze` |

Por que não Python: regerar 127 mil funções a cada mudança no lifter precisa levar segundos, e o lifter é um compilador com IR tipado (enums + `match`). Python + capstone funciona em recompiladores de jogos pequenos, não nesta escala, e o eflags do capstone é menos confiável. Por que não C++ + Zydis: o único ganho seria compartilhar o parser de fixups com o runtime, e isso já se resolve com **fonte única**: o carregador C++ não interpreta Mach-O; consome `fixups.bin` emitido pelo `sc-analyze`. **Determinismo:** `rust-toolchain.toml` e `Cargo.lock` fixados, só `BTreeMap`/ordem estável, saída ordenada por endereço, hash da árvore gerada conferido no CI (duas gerações → mesmo hash).

### D2 — Lifter: **tradução direta `iced-x86` → C++**, flags por liveness, teste por instrução contra x86 real
- **Estado da arte:** é o caminho dos recompiladores estáticos em produção (N64Recomp, XenonRecomp, ReXGlue). **Rejeitados:** *Sleigh/P-Code* (pilha do Ghidra + segundo compilador P-Code→C; o ganho em flags o teste por instrução já entrega); *Remill/McSema* (LLVM IR, não `.cpp` substituível; McSema descontinuado); *fork de recompilador x86* (nenhum maduro para Mach-O x86_64 + STABS).
- **Descoberta de código:** descida recursiva a partir de `LC_FUNCTION_STARTS` + `STABS FUN` + alvos de rebase/`lea` em `__text`; bytes de jump table são dados mesmo fora de `LC_DATA_IN_CODE`.
- **Flags:** cada instrução gera só as flags que alguma instrução **lê** antes da próxima escrita (liveness sobre o CFG da função, com os dados de flags do `iced-x86`). Flags vivas na fronteira de bloco viram locais; o Clang elimina o resto.
- **x87:** as 24 instruções reais (em `VscanfCore`, `%Lf`) usam `f80` em software, porque `long double` em `arm64` tem 64 bits.
- **MMX** (48 instruções, asm inline do VP6 e 2 funções de `SPGraphics`; nenhuma função mistura MMX e x87): `mm0`–`mm7` são 8 registradores de 64 bits próprios no `CpuCtx` (sem aliasing com a pilha x87); `emms` é no-op; as operações viram aritmética por lane sobre `uint64_t`, com a mesma validação por instrução. `pshufb` (1, SSSE3) e as 308 SSE3 entram no mesmo teste por instrução.
- **Estado de ponto flutuante (MXCSR/fenv):** o MXCSR fica no `CpuCtx`, por thread. **FTZ** (bit 15): `FPCR.FZ` fica 0 (no ARM ele equivale a FTZ+DAZ e não há `FEAT_AFP`), e cada operação aritmética SSE (escalar e, **por lane**, empacotada: `mulps`/`addps`/`subps`…) passa por `sc_ftz`, que zera o resultado quando ele é *tiny*. A decisão usa o **valor exato antes do arredondamento para a grade denormal** (o x86 detecta tininess depois de arredondar com expoente ilimitado): em `float`, o resultado é calculado em `double` e testado contra `FLT_MIN`; em `double`, o resíduo vem de `fma`/2Sum. Testar só o resultado arredondado erra quando ele arredonda para o mínimo normal: por exemplo, `(1−2⁻²⁴)·FLT_MIN` dá `0` no x86 com FTZ e `0x00800000` no teste ingênuo (medido). `min*`/`max*`/`mov*` não passam pelo flush; `min*`/`max*` seguem a semântica x86 (`a < b ? a : b`, devolvendo o 2º operando em NaN/`±0.0`), `cvt*2si` devolve `INT_MIN`/`INT64_MIN` em NaN/overflow, e NaNs produzidos são canonicalizados para o QNaN x86 (`0xFFC00000`/`0xFFF8000000000000`). **DAZ** (bit 6): zera entradas denormais, nas mesmas instruções. Thread nova nasce com MXCSR `0x1F80` (o XNU não herda o estado de FP), não com cópia do pai. **Arredondamento:** o código é gerado assumindo *nearest*; `ldmxcsr`/`fesetenv` com outro modo → `abort` com diagnóstico, e a consequência fixa é recompilar as unidades afetadas com `-ffp-model=strict` e o modo copiado para `FPCR.RMode`. O shim de `fegetenv`/`fesetenv` traduz o `fenv_t` x86 (16 B: control, status, mxcsr, reserved); o control word x87 alimenta o soft-f80. Teste por instrução com MXCSR `0x1F80` e `0x9F80`, incluindo vetores de borda em torno de `FLT_MIN`/`DBL_MIN`.
- **`rcpss`/`rcpps`/`rsqrtss`/`rsqrtps`** (`rsqrtss` 210, `rsqrtps` 65, `rcpps` 38 sites): resultado aproximado que **difere entre Intel, AMD e Rosetta** (sob Rosetta, `rsqrt(2.0)=0x3f350000`, ~8 bits). Referência única = o comportamento sob Rosetta, porque é o oráculo da Fase 3: medido uma vez de forma exaustiva sobre as entradas `float`, guardado como tabela comprimida (como faz o `rr`) e implementado no runtime por essa tabela. Essas 4 instruções ficam fora dos vetores do runner e são testadas contra a tabela.
- **C++ gerado sem UB e sem mudança de arredondamento:** compilado sempre com `-fno-strict-aliasing -fwrapv -ffp-contract=off`, nunca `-ffast-math`; todo acesso à memória guest passa por helpers (`memcpy`/`__atomic`, D5); aritmética em inteiros sem sinal; shifts mascarados como no x86. Os testes da Fase 2 rodam também com UBSan.
- **Validação do lifter:** para cada par (mnemônico, forma de operando) presente no binário, gera-se N=10.000 entradas aleatórias + casos de borda. **Os vetores de referência são produzidos num x86_64 Intel real** (runner Linux x86_64 Intel de CI, executando a instrução isolada; exceto as 4 aproximadas acima); a versão traduzida roda em `arm64` e compara registradores, flags definidas e memória. Flags *indefinidas* pela Intel para aquela instrução são excluídas. O Rosetta 2 não é referência de instrução (há bug conhecido de x87 no Rosetta em macOS 26/27, FB25702862).

### D3 — Modelo de memória: **imagem carregada como o `dyld` faz**, em qualquer endereço, com slide
- O runtime reserva uma região contígua de ~18 MB **onde o SO der** (`mmap` sem `MAP_FIXED`), copia `__TEXT` inteiro (mapeado `PROT_READ`, sem `EXEC`, preservando eventuais tabelas/constantes embutidas em `__text`) e `__DATA` em seus offsets originais, e calcula `slide = base − 0x100000000`. Na mesma reserva, logo após a imagem, fica a **faixa de imports**: 16 B por import de função e por stub devolvido por `dlsym` (D8).
- Ordem de aplicação, lida de `fixups.bin`:
  1. **Rebases** (`+slide`).
  2. **Binds e lazy binds** (todos de imediato, depois dos rebases, porque os slots lazy também são rebaseados para `__stub_helper`; `fixups.bin` preserva `addend`, p.ex. `__ZTVN10__cxxabiv117__class_type_infoE + 0x10`): import de **função** → endereço sintético na faixa de imports; import de **dado** → endereço de um objeto host com layout x86_64 (`___stack_chk_guard`, `___stderrp`, `__DefaultRuneLocale`…). `___CFConstantStringClassReference` aponta para o símbolo host, e as `__cfstring` (layout igual em x86_64 e arm64) passam direto para o CoreFoundation.
  3. **Weak binds**: os 64 recaem sobre slots já rebaseados para definições locais → não são aplicados. A imagem também declara **8 definições fortes** (`BIND_SYMBOL_FLAGS_NON_WEAK_DEFINITION`): `operator new/new[]/delete/delete[]` e variantes `nothrow`, sobre `EA::Allocator::GeneralAllocator`.
  4. Os **374 `__mod_init_func`** rodam em ordem de seção via `dispatch`. A classe de `__objc_nlclslist` (`+load` do ARCLite) não roda.
- No código emitido, todo acesso RIP-relativo vira `IMG + offset_constante`. Ponteiros de heap/pilha são ponteiros nativos 64-bit; `malloc`/`new` são o alocador nativo.
- **Os 24 imports de runtime C++** (`__cxa_*`, `std::exception` e afins, `std::__1::basic_string::append/assign/~`) são reimplementados no `sc-runtime` com **layout guest** e nunca repassados ao libc++ do host (garantindo o alocador determinístico de D9 e independência de ABI entre versões de libc++/Linux). Eles alocam e liberam pelo `operator new`/`delete` **guest** (`__Znwm`/`__ZdlPv` via `dispatch`), como acontece no processo original; imports de libc que devolvem memória ao chamador (`asprintf`, `strdup`…) alocam pelo shim de `malloc`. Objetos polimórficos construídos pelo runtime recebem vtables cujas entradas são endereços da faixa de imports.
- **Rejeitado:** mapear em `0x100000000` fixo. O executável `arm64` também é PIE com ASLR; `-pagezero_size`/`-image_base` é frágil e não portátil.

### D4 — Chamadas e saltos indiretos: **endereços guest como valores + dispatch exato**
- Ponteiros de função continuam sendo endereços guest (`+slide`): igualdade de ponteiros e vtables se comportam como no original.
- `dispatch(addr)`:
  - `addr` na **faixa de imports** → shim do import.
  - `addr` em `__text` com `(addr & 0xF) == 0` → tabela direta `fn[(addr − text_base) >> 4]` (~900 mil entradas, ~7 MB).
  - `addr` em `__text` desalinhado → vetor ordenado com os 737 inícios desalinhados (busca binária). A tabela direta **nunca** é consultada para endereço desalinhado.
  - Qualquer outro caso, ou entrada vazia → `abort` com diagnóstico (endereço, chamador).
- **`jmp` indireto**, classificado por reconhecimento positivo:
  - **Jump table:** fluxo de dados `lea base,[rip+T]` → `movslq (base,idx,4)` → `add base` → `jmp reg`, sem limite de distância entre as instruções. O número de entradas sai do `cmp`/`ja` que guarda o índice; emitido como `switch` com `goto`.
  - **Tail call:** altura de pilha estática 0 no `jmp` (depois do epílogo) ou `jmp *mem` através de GOT/vtable → `return dispatch(target)(ctx)`. Tail call **direta** (`jmp <função>`, ~2.511; `jmp` para stub, ~183) → `return fn(ctx)`. Toda tail call é emitida com `[[clang::musttail]]`, para não crescer a pilha do host.
  - **Resto → "desconhecido"**, que bloqueia o gate da Fase 0.
  - Limite da tabela, em ordem: `cmp`/`sub idx, imm` + `ja`/`jae`/`jbe`/`jb` com igualdade de valor por cópias, `movzx`, `and imm` e slots de pilha `[rbp/rsp+d]`; senão `and idx, imm`; senão `movzx` de byte (256). O resultado nunca pode passar do teto (próxima entrada de função, fim da faixa de `LC_DATA_IN_CODE`, próximo alvo de `lea` em `__text`). Limite por heurística não é aceito: vira `[[jump_table]]` em `overrides.toml`.
  - `jmp [T + idx*8]` com altura 0 e `T[0]` = outra função (ex.: `LPFDSPFuncTable` do Wwise) é tail call, não jump table. Fallthrough para outra entrada (6 casos, rótulos de asm inline do VP6 com símbolo) é tail call implícita.
- **Callbacks para código nativo** (`qsort`, `pthread_create`, `atexit`, `dispatch_async`, blocks `__NSConcreteStackBlock`, `CFRunLoop*`…): resolvidos dentro do shim de cada import que recebe ponteiro de função. O shim guarda o endereço guest e passa ao SO um trampolim nativo fixo que pega o `CpuCtx` da thread (criando `CpuCtx` e pilha guest sob demanda em threads do SO, como GCD e CoreAudio) e chama `dispatch(addr)`. Se o ponteiro recebido estiver na faixa de imports (ex.: `strcmp` passado ao `qsort`), o shim usa a função host diretamente. A lista fechada sai da Fase 0 e inclui ponteiros de função dentro de structs (render callback de `AudioUnitSetProperty`, `sigaction`).

### D5 — Ordem de memória (TSO do x86 → ARM64): **helpers `__atomic` sempre; acquire/release por padrão; relaxado só com evidência**
- O macOS não expõe o modo TSO do hardware para processos nativos (só o Rosetta usa). Mapeamento (o mesmo do FEX-Emu):
  - Load/store guest comum → `__atomic_load_n(p, __ATOMIC_ACQUIRE)` / `__atomic_store_n(p, v, __ATOMIC_RELEASE)` (LLVM emite `ldapr`/`stlr` com `+rcpc`). Não usamos inline asm, que impede otimização e deixa o TSan cego.
  - **Os 5 imports `OSAtomic*`** (`Add32`, `Add32Barrier`, `Add64`, `CompareAndSwap32/64`) são shims `__atomic_*` `seq_cst` e **nunca** são repassados à libkern do host (no arm64 a variante sem `Barrier` é *relaxed*; no x86_64 é `lock xadd`/`lock cmpxchg`, barreira total). O binário não tem `lock`/`cmpxchg` próprios; se o lifter encontrar algum, a tradução é a mesma (`seq_cst`, `casal`/`ldaddal`); `mfence` → `atomic_thread_fence(seq_cst)`; `pause` → `yield` com clobber de memória.
  - **Acessos sem forma RCpc no M1** (sem LRCPC3): 128 bits (`movaps`/`movups`/`movdqa`) → `ldr q` + `dmb ishld` / `dmb ish` + `str q`; escalar SSE → `ldapr` em GPR + `fmov`; `rep movs`/`rep stos` → fence antes e depois, acessos comuns dentro.
  - Acesso desalinhado: o helper testa **alinhamento natural** `(addr & (size - 1)) == 0`. Alinhado → `__atomic_load_n`/`__atomic_store_n` (`ldapr`/`stlr`, zero UB, passa UBSan, independe de LSE2); desalinhado → `memcpy` + `atomic_thread_fence(acquire/release)` (nunca `__atomic_*` sobre ponteiro desalinhado ou `aligned(1)`, que no Apple Clang gera UB ou libcall `___atomic_load`).
  - **Exceção da pilha:** acesso relativo a `rsp` — e a `rbp` **somente** quando `rbp` é provadamente inicializado com `rsp` no prólogo e nunca redefinido (há 2.488 funções sem `push rbp` inicial) — usa ordem *relaxed* só se a função **não materializa endereço do próprio frame** (nem `lea r,[rsp/rbp+x]`, nem `mov r,rsp/rbp`). Caso contrário, segue a regra geral.
- Chave por unidade de tradução `SC_TSO=1` (acquire/release) ou `SC_TSO=0` (*relaxed* — continua `__atomic`, sem UB, e vira `ldr`/`str` comuns). **No alvo x86_64 a ordem é sempre acquire/release**, que compila para `mov` comum, sem custo.
- **Critério para `SC_TSO=0` numa unidade:** build diagnóstico `SC_MEM=plain` (acessos C++ comuns, só para o TSan enxergar corridas) com `-fsanitize=thread`, rodando o cenário de janela da Fase 4. A unidade só relaxa com ≥ 90% das suas funções executadas nessas rodadas (cobertura medida) e nenhum relato do TSan. Qualquer relato posterior a devolve para `SC_TSO=1`.

### D6 — Pilha, ABI, variádicos e `setjmp`
- **Pilha virtual por thread:** 8 MB via `mmap` + guard page, apontada por `ctx->rsp`. É memória nativa, então ponteiros para locais (`lea rdi,[rbp-0x40]`) valem para libc/OpenGL. O shim de `pthread_create` dá à thread host pelo menos 8 MB de pilha nativa, ignorando o tamanho pedido pelo guest, porque os frames gerados são maiores que os originais; `_pthread_attr_setstack`, `_pthread_get_stackaddr_np` e `_pthread_get_stacksize_np` operam sobre a pilha virtual guest. `call` empurra o endereço de retorno guest (8 bytes) para manter alinhamento e offsets de frame idênticos; o retorno real é o `return` do C++.
- **Shims de import** recebem o `CpuCtx` e leem argumentos pela System V AMD64 (`rdi..r9`, `xmm0..7`, pilha a partir de `rsp+8`, acima do endereço de retorno empurrado pelo `call`); ao sair, emulam o `ret` (`rsp += 8`). Structs por valor seguem a classificação SysV (INTEGER/SSE/MEMORY), gerada a partir da assinatura do import.
- **Variádicos:** os 9 imports de formato (`printf`, `fprintf`, `sprintf`, `snprintf`, `asprintf`, `vfprintf`, `vsnprintf`, `sscanf`, `vsscanf`) usam um despachante portátil no `sc-runtime` que lê os argumentos na sequência SysV (GPR, depois `xmm`, depois pilha — ou percorrendo a `va_list` x86_64 de 24 bytes na memória guest) e delega **uma especificação por vez** para `snprintf`/`sscanf` nativo, sem forjar `va_list` host (portável entre `arm64` e `x86_64`). Variádicos sem formato (`open`, `fcntl`, `ioctl`) têm shims dedicados de argumento opcional.
- **`_setjmp`/`_longjmp` são intrínsecos do lifter**, não shims: `setjmp` guest → `setjmp` host (já marcado `returns_twice`) num `jmp_buf` host guardado numa **tabela lateral por thread com chave no endereço do `jmp_buf` guest** (o `jmp_buf` guest, 148 B, vive embutido em `png_struct`/error manager do libjpeg e não pode ser alterado; o do host tem 192 B), junto com snapshot de `rsp`/`rbp`/`rbx`/`r12`–`r15` do ctx; `longjmp` guest restaura esse snapshot e faz `longjmp` host. Funções que chamam `setjmp` são emitidas sem estado guest em locais C++. `_longjmp` usado como valor (`__data`) entra na faixa de imports e cai no mesmo intrínseco.

### D7 — Exceções C++
- **Exceção guest = exceção C++ nativa** `struct GuestException { uint64_t obj; uint64_t type_info; uint64_t dtor; uint32_t catch_count; }`.
  - `___cxa_allocate_exception`/`___cxa_throw` (runtime, D3) alocam o objeto guest (via `__Znwm`) e fazem `throw GuestException`.
  - O `sc-recomp` decodifica a LSDA de cada função (call-site table + action table); as 7.958 LSDAs vêm todas do índice de `__unwind_info` (nenhuma FDE de `__eh_frame` traz LSDA), já lidas pelo `sc-analyze` (`eh.rs`). Antes de cada call site coberto (e **antes** de `call` decrementar `ctx->rsp -= 8`), guarda em locais C++ o `rsp`, `rbp`, `rbx` e `r12`–`r15` do ctx; envolve a chamada em `try { … } catch (GuestException& e)`. O `catch` **restaura esses registradores** (o epílogo das funções intermediárias não rodou), coloca o ponteiro de controle (`&e`) e o seletor em `rax`/`rdx` e faz `goto` para o landing pad.
  - `___cxa_begin_catch(rax)` incrementa `catch_count` e devolve `e.obj`; `___cxa_end_catch()` decrementa e chama `dtor(e.obj)` + `__ZdlPv` ao zerar; `_Unwind_Resume(rax)` relança o mesmo `GuestException`.
  - Seleção de tipo: só há 2 `type_info` (`std::exception`, `cError`, sem herança entre eles), comparados por endereço; entrada nula na type table = `catch(...)`. Filtro negativo (especificação de exceção): exceção fora da lista → `___cxa_call_unexpected` → `std::terminate`; especificação vazia → sempre `terminate`.
- O código guest nunca é desenrolado pelo unwinder do host: os frames guest são frames C++ do código gerado, com unwind info do próprio Clang.

### D8 — Fronteiras de plataforma (ObjC/Cocoa, EAWebKit, sistema)
- **ObjC/Cocoa:** as funções guest que chamam `objc_msgSend` ou são métodos ObjC (de `__objc_classlist`/`__objc_const`) entram em `overrides.toml` como `manual`, reescritas sobre **SDL3** (janela, eventos, contexto GL, loop principal). O runtime ObjC não é emulado; `objc_msgSend` sem override → `abort` com o nome do seletor.
- **EAWebKit:** o corte é no shim de `dlsym`, que devolve endereços da faixa de imports ligados a stubs que registram a chamada e retornam valores neutros. A UI vira overlay ImGui para carregar cidade (Fase 4). Recompilar `EAWebKit.so` não está no plano.
- **Rede/Origin/Steam (`UTFNetwork`, `OriginSDK`, `gglibsteam_api`):** override para modo offline.
- **Handler de crash** (`EA::Debug::ExceptionHandlerApple`: `task_set_exception_ports`, `thread_get_state`) → override no-op.
- **Áudio (Wwise):** recompilado; dispositivo de saída é um shim (silêncio até a Fase 4, depois SDL3 audio).

### D9 — Oráculo: **`sc-oracle` roda o código original sob Rosetta 2**
- Processo `x86_64` (C++20) que usa o **mesmo carregador de D3** (mesmo `fixups.bin`), mas também mapeia `__text` como RX, roda os `__mod_init_func` e chama funções pelo endereço com entradas controladas.
- **Mesmo programa nos dois lados:** o oráculo usa **a mesma tabela de shims do runtime** (o mesmo fonte, compilado em `x86_64`) para **todos** os imports, inclusive GL no-op, rede offline e `objc_msgSend` que aborta; nenhum import vai direto para a libc real. Cada função `manual` do `overrides.toml` é desviada com um `jmp` no `__text` mapeado para o mesmo fonte de `src/manual`, compilado em `x86_64`. Shims e overrides recebem `CpuCtx`; no oráculo, um trampolim asm genérico copia registradores ↔ `CpuCtx`. Assim, a única diferença entre os lados é a execução do código guest (original sob Rosetta vs recompilado).
- **Unwind:** a imagem mapeada à mão não é conhecida pelo `dyld`, então o oráculo registra `__unwind_info`/`__eh_frame` via `__unw_add_find_dynamic_unwind_sections` (libunwind do sistema). Sem isso, um `cError` do ArgScript vira `std::terminate`.
- **Determinismo do oráculo e do runtime:** relógio (`mach_absolute_time`, `gettimeofday`, `clock`), RNG de sistema (`rand`, `random`, `arc4random`), contagem de threads **e alocação** (`malloc/calloc/realloc/free/mmap`, que alimentam o `EA::Allocator::GeneralAllocator` da própria imagem) passam pelos **mesmos shims controlados** nos dois lados. No modo de teste, imagem, arena de alocação e pilhas (via `pthread_attr_setstack` no oráculo) são mapeadas no **mesmo endereço de hint ≥ `0x8000000000`** nos dois processos — faixa honrada tanto em `arm64` quanto em `x86_64`/Rosetta 2 (hints baixos como `0x200000000` são ignorados pelo `arm64`), porque contêineres como `eastl::hash_set<GB::cEcoUnit const*>` iteram na ordem dos endereços; se o SO não honrar o hint, a rodada aborta.
- Usado para: (i) teste por função da Fase 2, (ii) trace da Fase 3. Funções com x87 são validadas pelo teste por instrução (D2), não pela comparação via Rosetta.

---

## 4. Riscos Residuais e Mitigação

| # | Risco | Mitigação | Detectado em |
|---|---|---|---|
| R1 | Flag errada em instrução rara | D2: vetores de x86 real, 100% das formas presentes | Gate Fase 2/3 |
| R2 | Ponteiro absoluto escondido ou switch não reconhecido | D3/D4: gate de fixups, de alvos indiretos e "0 desconhecido" | Gates Fase 0/1 |
| R3 | Corrida que só aparece com modelo fraco | D5: acquire/release por padrão; relaxar só com TSan + cobertura | Fase 4 |
| R4 | Custo do TSO emulado (FEX relata até ~10× no pior caso) | D5 + gate de desempenho da Fase 4 com consequência fixa | Gate Fase 4 |
| R5 | GlassBox acoplada a gráfico/UI no tick | Fase 3 com GL no-op que devolve IDs válidos | Gate Fase 3 |
| R6 | Falso positivo/negativo no diferencial (heap, RNG, tempo) | D9: shims controlados desde a Fase 3; comparação por save serializado / grafo de objetos | Fases 3 e 5 |

---

## 5. Plano de Execução em Fases (Gates com Consequência Fixa)

### Fase 0 — Auditoria (subcomandos de `sc-analyze`) (1–2 dias) — **concluída**
- [x] Descida recursiva; recontagem da ISA (§2.6) por módulo (`SC`/`GB`/`SP` vs libs).
- [x] Listas fechadas: imports que recebem callback (D4), imports de dado (D3), funções para override de plataforma (D8).
- [x] Classificar todos os `jmp` indiretos (D4): jump table / tail call / desconhecido.
- **Gate:** 0 `jmp` "desconhecido". Cada desconhecido vira entrada manual em `overrides.toml` (ou regra nova do reconhecedor com teste) antes da Fase 1.
- **Resultado** (`cargo run -p sc-analyze --release -- audit`, saída em `out/phase0/`, 2 execuções com o mesmo hash): 0 desconhecido, 0 limite heurístico (1 tabela em `overrides.toml`: `CAkBankMgr::LoadBank`), 0 anomalia de decodificação. Listas: 889 imports = 803 função + 86 dado (classificados pelo host via `dlsym`/`dladdr`; `imports.tsv`, `data_imports.tsv`); **20** imports que recebem ponteiro de função (`callbacks.tsv`: `qsort`, `pthread_create`, `pthread_key_create`, `___cxa_atexit`, `___cxa_throw` (dtor), `signal`, `sigaction`, `AudioUnitSetProperty`, `AUGraphSetNodeInputCallback`, `CVDisplayLinkSetOutputCallback`, `_Block_copy`/`_Block_object_assign`/`_Block_object_dispose`, `hash_search`, `dlsym` e os do ObjC/arclite); **2.006** funções para override de plataforma (`platform_overrides.tsv`: 1.840 rede/Origin, 130 métodos ObjC, 22 que chamam `objc_msgSend*`, 26 `ExceptionHandlerApple`, 10 de handler de crash). Cada regra do reconhecedor tem caso de regressão em `cargo test`.

### Fase 1 — Indexador, carregador e esqueleto (3–5 dias) — **concluída**
- [x] `symbols.sqlite` (funções, `.cpp` original, vtables, jump tables, imports) e `fixups.bin`.
- [x] Carregador D3 (biblioteca C++ compartilhada por `sc-runtime` e `sc-oracle`).
- [x] Árvore `src/recomp/...` + `overrides.toml`, com uma função C++ vazia por função original.
- **Gate:** (a) 100% dos bytes de `__text` atribuídos a função, jump table ou padding; (b) 35.070/3.548/789/64 fixups contados pelo parser próprio, e todo bind de função resolve para um endereço registrado na faixa de imports; (c) todo slot de vtable e todo rebase em `__text` é início de função ou import; (d) duas gerações → mesmo hash; (e) lista de desvios do oráculo = lista `manual` do `overrides.toml`. Qualquer item falhou → corrigir antes da Fase 2.
- **Resultado:** `sc-analyze index` (SHA-256 `symbols.sqlite` = `72a3ded3…`, `fixups.bin` = `95d2e0d3…`, 718 KB; 1.994 vtables / 22.461 slots código + 3.347 `___cxa_pure_virtual`; 25.203 rebases em `__text`; 0 inválidos); carregador C++20 `libsc_loader.a` + trampolim asm `sc_oracle_bridge.S` com `test_loader` passando em `arm64` (142/142) e `x86_64` Rosetta 2 (157/157, executando `EA::StdC::FNV1`/`CRC32` direto do `__text` e 3 overrides via `CpuCtx`, hint `0x8000000000` honrado nos dois); `sc-recomp skeleton` gerou **1.619 `.cpp`** (1.617 fontes + `dispatch_table.cpp` + `oracle_overrides.cpp`, 128.474 funções, 901.478 entradas em `g_sc_text_table`, 737 desalinhadas, `tree_sha256` = `8d35e8c8…` idêntico em 2 execuções, compila com `-std=c++20 -Wall -Wextra -Wpedantic -Werror`). `cargo test --workspace`: 17 testes ok, 0 warnings.

### Fase 2 — Lifter e prova de conceito (1–2 semanas) — **concluída**
- [x] Tradução das instruções do conjunto de 99% (recontado na Fase 0) + `CpuCtx` + pilha virtual + dispatch.
- [x] Teste por instrução (D2) para todas as formas desse conjunto, com `SC_TSO=1` e `SC_TSO=0`, mais UBSan.
- [x] 20 funções puras do jogo (hash/strings, `SP::cPropertyList`, utilitários `GBLib`) comparadas com `sc-oracle` sobre 10.000 entradas cada.
- **Gate:** 0 divergência no teste por instrução e nas 20 funções, em `-O3` `arm64`. Divergência → corrigir o lifter; não se avança com divergência aberta.
- **Resultado:** runtime de primitivas (`sc_mem.h`/`sc_fp.h`/`sc_flags.h`/`sc_runtime.cpp`, 408 checks `arm64`, 416 `x86_64` incl. 300k casos FP vs asm inline, 0 divergências); lifter `sc-recomp` cobrindo **188/188 formas (99,004%)** e já **648/673 formas totais (99,9%+)**, levantando **128.255/128.474 funções** com 0 erros de CFG e compilando limpo com `-Wpedantic -Werror`; teste diferencial por instrução: **188 × 10.000 × 3 variantes `arm64`** (`-O3 SC_TSO=1`, `-O3 SC_TSO=0`, `-O1 UBSan`) = **5.640.000 execuções, 0 divergências** (18/18 mutações detectadas; referência gerada sob Rosetta 2, harness portátil para CI Intel x86_64); PoC de **20 funções reais** (`--transitive` = 54 funções, 1.701 instruções) × 10.000 × 3 variantes `arm64` = **600.000 execuções, 0 divergências**; `ctest out/build-x86_64` (Rosetta 2 nativo) **17/17 ok** com `sc_poc20_oracle_determinismo` batendo byte a byte com `poc20_ref.bin`, e `cargo test --workspace` **45/45 ok** sem skips nem warnings.

### Fase 3 — Headless: DBPF + GlassBox (2–4 semanas) — **concluída**
- [x] Cobertura de 100% das formas de instrução recontadas, com teste por instrução.
- [x] Shims libc/POSIX, threads (D5/D6), exceções (D7), `setjmp` (D6), shims controlados (D9), GL no-op.
- [x] Cidade de referência `tests/ref-city.save`: criada uma vez no jogo original, ~50 mil habitantes, guardada fora do repositório público *(gate executado com a cidade `.egb` mais rica do bundle, 497 unidades / 2,9 MB; `sc_phase3_gate.sh` aceita qualquer `ref-city.save` via `--city`)*.
- [x] Carregar `.package` real, inicializar `GB::cEcoGame` headless, carregar `ref-city` e rodar 1.000 ticks; o mesmo no `sc-oracle`.
- **Pré-condição:** duas rodadas do oráculo geram saves idênticos. Se não gerarem, as rodadas de comparação usam o sistema de jobs (`SP::cJobThread`) com um worker só.
- **Gate:** 1.000 ticks sem crash e **save serializado pelo próprio jogo** idêntico byte a byte ao do oráculo a cada 100 ticks (10 pontos). A rodada inteira é feita duas vezes: thread do tick com MXCSR `0x1F80` e com `0x9F80` (o FTZ que `rw::graphics::Device::Initialize` liga). Divergência → bissecção por trace de chamadas entre os dois lados até a função culpada; não se avança com divergência aberta. Tempo por tick (`SC_TSO=1`) é registrado; não bloqueia aqui.
- **Resultado:** ISA **673/673 formas (100,000%)** (MMX, x87 soft-f80, LUT `rcp`/`rsqrt` medida sob Rosetta 2 com **0 divergências em 8 × 2³² entradas**); exceções D7 (**7.958/7.958 LSDAs**, 178 checks normal+UBSan) e `setjmp`/`longjmp` intrínsecos D6; **889/889 imports** registrados (803 funções: 323 `libSystem`, 337 OpenGL no-op com IDs/buffers, 124 plataforma/ObjC, 19 `libc++` layout guest + 86/86 dados + 59 overrides D8 `manual`); `sc-recomp emit` paralelo gera **128.474 funções** (1.619 `.cpp`) em 3,2 s determinísticos → `libsc_recomp_game.a` (135 MB, 0 warnings); `sc_headless` (`arm64`) × `sc_oracle_headless` (`x86_64` Rosetta 2, `runtime/tools/sc_phase3_gate.sh`): `init` (374 `__mod_init_func`, 5,1 ms vs 114 ms), `dbpf` (`SimCity_App.package`, 2.487 registros, 481,7 MB descomprimidos, SHA-256 idêntico, 5,85 s vs 6,41 s) e **`GB::cEcoGame` 1.000 ticks** (`city_1_1949944732_134646509_4226517216.egb`, `SimTicks 206→1206`, `WriteInternal` a cada 100 ticks): **11/11 saves idênticos byte a byte** em oráculo×oráculo, `arm64`×oráculo (`0x1F80`) e `arm64`×oráculo (`0x9F80`, 0 divergências); tempo dos 1.000 ticks em `SC_TSO=1`: **16,1 ms/tick** (`arm64`) vs **4,1 ms/tick** (Rosetta 2). Suítes: `ctest out/build-arm64` **21/21**, `ctest out/build-x86_64` **19/19**, `cargo test --workspace` **45/45**, 0 warnings.

### Fase 4 — Janela: SDL3 + OpenGL + UI stub (1–2 meses) — **concluída**
- [x] Overrides de `AppDelegate`/`CanvasController`/loop principal em SDL3 (D8).
- [x] 328 imports OpenGL → passthrough para contexto Core 3.2+ via SDL3 (macOS: OpenGL nativo, ainda entregue em `arm64`).
- [x] Stubs de `EAWebKit` via `dlsym`; overlay ImGui para carregar cidade; áudio Wwise → SDL3.
- [x] Rodadas TSan de D5 neste cenário.
- **Gate:** `ref-city` renderizando em janela nativa `arm64`, com percurso de câmera gravado de 60 s, a **≥ 30 fps de média** no M1 Max. Abaixo disso → aplicar o critério de D5 nos módulos mais quentes do perfil e medir de novo. Esgotadas as unidades elegíveis, o fps é registrado, a Fase 5 começa e a ordem de migração passa a ser a dos módulos mais quentes do perfil (C++ migrado não paga TSO emulado).
- **Resultado:** `sc_simcity` (`arm64` nativo, 147 overrides `manual` em `overrides.toml` + `src/manual/sc_manual_sdl3.cpp`), **337/337 imports OpenGL** (328 `gl*` + 9 `CGL*`) em **OpenGL 4.1 Metal / 3.2 Core** (`test_gl_real` 332 checks, 0 erros GL), **19/19 imports de áudio Wwise → SDL3** (`test_audio_sdl3` 293 checks, normal/UBSan/TSan limpos), overlay **Dear ImGui v1.93.1** (`test_ui_overlay` 363 checks, 0 leaks, 284 cidades `.egb`, janela visível corrigida para ignorar `SetVisible(false)` do boot sem EAWebKit). Percurso gravado de câmera de **60 s** sobre a cidade carregada (`-O2 SC_TSO=1`, 1280×720, ~120 draw calls/frame, **0 erros GL**): **65,3 / 64,0 fps** sem teto/vsync (1% low 35,8/32,7), **58,1 / 58,4 fps** com vsync 60 Hz, **53,3 fps** no teto "60 fps" do jogo (e 28,8–29,5 fps sob o teto artificial de 33 ms `OptionFramerateCap=2` do próprio jogo); `-O3` nas 40 unidades quentes → 67,9 fps (+5,1%). **TSan D5 (`SC_MEM_PLAIN=1 -fsanitize=thread`):** 34 relatos em 10 s / 53 em 120 s (todos no código levantado do Wwise/motor; **0 corridas no runtime, shims ou código manual**; 48 unidades elegíveis a `SC_TSO=0` dão só +1,4% → mantido `SC_TSO=1`). Suítes: `ctest out/build-arm64` **27/27**, `ctest out/build-x86_64` **19/19**, 0 warnings.

### Fase 5 — Migração incremental + Legibilidade Mecanizada + Batch API (em andamento)
- [x] **Passo 5.1 — Extrator factual de tipos + anotador:** cruza `symbols.sqlite` (demangled, vtables, `operator new(N)` → `sizeof`) + **trace de `vptr` em execução** nos 1.000 ticks da Fase 3 + dicionário reverso de hashes FNV (strings do binário e `.package`); emite headers `.h` de layout por classe e anota em comentário os slots virtuais e hashes no `.cpp` levantado (sem alterar a semântica).
- [ ] **Passo 5.2 — `sc-recomp emit --typed` (Lifter Estruturado para todas as 128 mil funções):** pass SSA + promoção de registradores a variáveis locais + estruturação de CFG (`cmp`/`jcc`/`goto` → `if`/`else`/`while`/`for`, 773 jump tables → `switch`) + inversão de `else` / early return + acesso a campos `self->campo` via `sc::field<T>` (mantendo D5 TSO) + chamadas diretas/vcalls nomeadas (`mpEcoGame->CreateUnit(...)`). Fallback automático por função quando uma pré-condição não fecha; **gate único:** recompila todas as 128 mil funções e valida nos **1.000 ticks com 11/11 saves idênticos byte a byte**.
- [ ] **Passo 5.3 — Organização por classe + `clang-tidy` / `clang-format`:** separa funções em `Modulo/cClasse.{h,cpp}` (eliminando `_no_source.cpp` monolítico) e aplica faxina determinística de AST (`readability-else-after-return`, `readability-simplify-boolean-expr`, `readability-redundant-control-flow`, `clang-format`), revalidando nos 1.000 ticks.
- [ ] **Passo 5.4 — Nomes em massa em 2 passadas (`claude-haiku-5-5` Batch API + `clangd` LSP):** (a) 2 passadas por classe com dossiê de uso/callers para todos os campos `m_0x*` (headers + comentários `--renames` em `src/recomp/`); (b) após o Passo 5.2, segunda onda para parâmetros, variáveis locais e constantes mágicas/`enum`s via `clangd` LSP (sem alterar lógica).
- [x] Harness diferencial: versão recompilada vs C++ migrado, com shims controlados (D9), alocador determinístico (arena com endereços reproduzíveis) e comparação do grafo de objetos alcançável a partir dos argumentos (não dos endereços).
- [x] Piloto de $1–2 na Batch API em `GBEcoGameEffect.cpp`: medir taxa de compilação e de aprovação no diferencial.
- [ ] Ordem de migração manual/pontual (últimos ~8%, ex. templates `eastl::` inlineados): `GlassBox` → `SCTransport` → `SCTerrain`/`SCGraphicsCityBoxBoundary` → `SCUI`.
- [ ] **Extensão UI (Pós-Fase 4 — Ultralight `arm64`):** substituir os stubs de `SP::cEAWebKitWebView` por `ultralight::View` offscreen (`BitmapSurface`) + JavaScriptCore síncrono (`window.Client`) + leitor DBPF RefPack + shim XHR síncrono + `OnCreateChildView`, restaurando menus e HUD originais em `arm64` nativo (PoC isolado validado em `out/ultralight_poc/REPORT.md`).
- **Gate por função migrada:** passa no diferencial + nos 1.000 ticks da Fase 3 com save idêntico. Sem isso, o override não entra.
- **Resultado (teto mecânico + Batch API + `clangd` LSP, gasto acumulado US$ 20,26):**
  - **Passo 5.1 (`sc-analyze types` + `sc_vptr_trace` + `sc-recomp --annotate`):** 8.681 classes, 1.190 `sizeof` provados, 39.938 campos (**15.456 com tipo C++ provado**), 500 hashes FNV-1, **2.000/2.000 headers C++20** compilando limpo com `-Wall -Wextra -Werror`. Trace dinâmico (`sc_headless` 1.000 ticks + `sc_simcity` 300 frames = 240,2 M chamadas, 7.127 sites, 977 `vptr`) elevou vcalls resolvidas 1-para-1 de 7.088 para **11.493 (+62%)**. `sc-recomp emit --annotate` inseriu **205.263 comentários** determinísticos em toda `src/recomp/` com **`libsc_recomp_game.a` idêntica byte a byte** e **11/11 saves de 1.000 ticks idênticos ao oráculo**.
  - **Harness diferencial (`sc_diff_fn`) + Piloto `GBEcoGameEffect.cpp` (70 funções, Sonnet 4.6, US$ 1,44):** compilação saltou de 46/70 (65,7%) → **60/70 (85,7%)** com auto-declarador mecânico ($0) → **70/70 (100%)** após 1 rodada `--retry-from-verify` ($0,15). No diferencial real (`sc_diff_fn`, 22 funções × 20.000 casos × MXCSR `0x1F80`/`0x9F80`, controle `--self` 22/22): **21/22 (95,5%) com 0 divergências** e **1 falha semântica real** (`cTransform::operator=` tratou NaN com `==` C++ em vez de `ucomiss`/`jne` x86; 0 divergências sem NaN).
  - **Escala em massa (`tools/sc-migrate` + `clangd` 21 LSP):** Lote A Haiku 4.5 (`--asm-only`, 6.058 métodos `GB`/`SC`/`SP` em `GlassBox`/`SCTransport`/`SCTerrain`/`SCGraphicsCityBoxBoundary`, US$ 14,45) gerou `metadata/renames.toml` com **121 renames aprovados** (≥2 votos e ≥2/3 consenso em 61 classes), aplicados em `out/phase5/headers_named/` (`clangd` LSP + aplicador determinístico idêntico byte a byte, **2.000/2.000 headers compilam limpo**). Lote B Sonnet 4.6 (5 arquivos `GlassBox/GBLib`, 191 métodos `GB::`, US$ 4,02): **181/191 (94,8%)** compilam na Rodada 1 → **191/191 (100%)** após retry. Relatórios detalhados em `out/phase5/annotate_report.md` e `out/phase5/PHASE5_CEILING_REPORT.md`.

---

## 6. Registro da Revisão Adversária

| Rodada | Revisor | Nota | Veredito | Bloqueadores → correção |
|---|---|---:|---|---|
| 1 | Binário/runtime | 4 | Reprovado | Landing pad sem restaurar callee-saved → D7 snapshot por call site; dispatch desalinhado → D4 tabela só com `addr&0xF==0` |
| 1 | Arquitetura/estado da arte | 6 | Reprovado | Import usado como valor → D3/D4 faixa de imports; UB/reordenação com `SC_TSO=0` e no x86_64 → D5 helpers `__atomic` sempre |
| 2 | Plano inteiro | 5 | Reprovado | Atomicidade via `OSAtomic*` relaxed no host → D5 shims `seq_cst`; save da Fase 3 dependente de endereço de heap → D9 arena e hints iguais nos dois lados; MXCSR/fenv não modelado → D2 FTZ/DAZ/arredondamento |
| 3 | Plano inteiro | 6 | Reprovado | `rcp`/`rsqrt` diferem entre x86 real e Rosetta → D2 tabela única medida sob Rosetta; `sc_ftz` sobre resultado arredondado erra no mínimo normal → D2 decisão pelo valor exato; oráculo sem os overrides/shims do runtime → D9 mesma tabela de shims e desvios `manual` (aplicado, sem 4ª revisão) |

Também corrigidos na rodada 1: RTTI ausente, x87 real (24), jump tables (~773, 66 fora de `LC_DATA_IN_CODE`), `setjmp`/`longjmp`, unwind no oráculo, ordem de fixups e `__mod_init_func`, oráculo de instrução em x86 real, UB do C++ gerado, gates de desempenho com consequência fixa.

Na rodada 2: `jmp_buf` em tabela lateral, `-ffp-contract=off`, saída do gate da Fase 4, 24 imports de runtime C++ (`basic_string` com layout guest), tail calls diretas, convenção de pilha dos shims, `catch(...)`, `__text` RX no oráculo, callbacks em structs.

Na rodada 3: `operator new/delete` fortes da imagem usados pelos imports de runtime C++, flush por lane nas empacotadas, MXCSR de thread nova, `musttail`, pilha host de 8 MB por thread, gate da Fase 3 com e sem FTZ.

**Fechamento final (verificado no `SimCitysub`, Apple Clang 21 e Rosetta 2):** alinhamento natural em D5 (evita UB/UBSan e libcall `___atomic_load`) + guarda de `rbp` para funções sem `push rbp`; variádicos portáteis sem forjar `va_list` host + `open`/`fcntl`/`ioctl` (D6); contrato de `rax`/`___cxa_begin_catch`/`___cxa_end_catch` e `save_rsp` pré-`call` (D7); semântica x86 de `min*`/`max*`/`cvt*2si`/QNaN (D2); `__text` mapeado `PROT_READ` + `addend` em binds (D3); `pthread_*stack*` na pilha guest (D6) e hint de `mmap` ≥ `0x8000000000` (D9). **Plano fechado — pronto para execução a partir da Fase 0.**
