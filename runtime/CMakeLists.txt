# runtime/ — carregador D3 compartilhado (sc-runtime arm64 / sc-oracle x86_64 sob Rosetta 2) e base
# do runtime da Fase 2 (sc_mem.h, sc_fp.h, sc_flags.h, sc_runtime.h/.cpp, sc_lift_rt.h).
#
#   cmake -S runtime -B out/build-arm64  -DCMAKE_OSX_ARCHITECTURES=arm64  && cmake --build out/build-arm64  && ctest --test-dir out/build-arm64
#   cmake -S runtime -B out/build-x86_64 -DCMAKE_OSX_ARCHITECTURES=x86_64 && cmake --build out/build-x86_64 && ctest --test-dir out/build-x86_64
cmake_minimum_required(VERSION 3.20)
project(sc_runtime LANGUAGES C CXX ASM)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

if(CMAKE_OSX_ARCHITECTURES MATCHES ";")
  message(FATAL_ERROR "Use uma arquitetura por diretório de build (arm64 ou x86_64), não universal")
endif()

set(SC_WARN -Wall -Wextra -Werror)
# D2: todo .cpp do runtime e do código gerado compila sem strict aliasing, com overflow com sinal
# definido e sem contração de FMA (nunca -ffast-math).
set(SC_RT_FLAGS -fno-strict-aliasing -fwrapv -ffp-contract=off)
set(SC_CXX_FLAGS ${SC_RT_FLAGS} ${SC_WARN})

get_filename_component(SC_REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(SC_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub" CACHE FILEPATH "SimCitysub original")
set(SC_FIXUPS_PATH "${SC_REPO_ROOT}/out/phase1/fixups.bin" CACHE FILEPATH "fixups.bin gerado por sc-analyze index")

# libsc_loader.a — o .S só tem conteúdo em x86_64 (trampolim do oráculo).
add_library(sc_loader STATIC
  src/sc_loader.cpp
  src/sc_recomp_support.cpp
  src/sc_oracle_bridge.S)
target_include_directories(sc_loader PUBLIC include PRIVATE src)
target_compile_options(sc_loader PRIVATE $<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS}>)

# libsc_runtime.a — pilha virtual, tabela de shims e dispatch (D4/D6).
add_library(sc_runtime STATIC src/sc_runtime.cpp src/sc_eh.cpp src/sc_setjmp.cpp src/sc_eh_register.cpp)
target_link_libraries(sc_runtime PUBLIC sc_loader)
target_compile_options(sc_runtime PRIVATE ${SC_CXX_FLAGS})

add_executable(test_loader tests/test_loader.cpp)
target_link_libraries(test_loader PRIVATE sc_loader)
target_compile_options(test_loader PRIVATE ${SC_CXX_FLAGS})
target_compile_definitions(test_loader PRIVATE
  SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
  SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")

enable_testing()
add_test(NAME test_loader COMMAND test_loader)

# test_runtime_primitives em variantes. Cada variante recompila o runtime inteiro com as próprias
# flags (assim o UBSan cobre também sc_runtime.cpp e o loader). test_lift_rt_pedantic.cpp confere
# que sc_lift_rt.h compila com -Wpedantic, como o código gerado.
set(SC_RT_ALL_SOURCES src/sc_runtime.cpp src/sc_eh.cpp src/sc_setjmp.cpp src/sc_eh_register.cpp src/sc_loader.cpp src/sc_recomp_support.cpp src/sc_oracle_bridge.S)
set_source_files_properties(tests/test_lift_rt_pedantic.cpp PROPERTIES COMPILE_OPTIONS -Wpedantic)
function(sc_add_primitives_variant name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  add_executable(${name} tests/test_runtime_primitives.cpp tests/test_lift_rt_pedantic.cpp ${SC_RT_ALL_SOURCES})
  target_include_directories(${name} PRIVATE include src)
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_compile_definitions(${name} PRIVATE
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")
  add_test(NAME ${name} COMMAND ${name})
  set_tests_properties(${name} PROPERTIES LABELS runtime_primitives TIMEOUT 600)
endfunction()

sc_add_primitives_variant(test_runtime_primitives_tso1 COPTS -O3 -DSC_TSO=1)
sc_add_primitives_variant(test_runtime_primitives_tso0 COPTS -O3 -DSC_TSO=0)
sc_add_primitives_variant(test_runtime_primitives_plain COPTS -O3 -DSC_MEM_PLAIN=1)
sc_add_primitives_variant(test_runtime_primitives_ubsan
  COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
  LOPTS -fsanitize=undefined)
add_custom_target(check_runtime_primitives
  COMMAND ${CMAKE_CTEST_COMMAND} -L runtime_primitives --output-on-failure
  DEPENDS test_runtime_primitives_tso1 test_runtime_primitives_tso0 test_runtime_primitives_plain
          test_runtime_primitives_ubsan
  WORKING_DIRECTORY ${CMAKE_BINARY_DIR})

# ---- Fase 3, Etapa 2: exceções C++ guest (D7) e setjmp/longjmp intrínsecos (D6) -------------------
# Mesmo fonte em duas variantes (normal e UBSan), recompilando o runtime inteiro com as flags.
function(sc_add_eh_setjmp_variant name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  add_executable(${name} tests/test_eh_setjmp.cpp ${SC_RT_ALL_SOURCES})
  target_include_directories(${name} PRIVATE include src)
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
  set_source_files_properties(tests/test_eh_setjmp.cpp TARGET_DIRECTORY ${name} PROPERTIES COMPILE_OPTIONS -Wpedantic)
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_compile_definitions(${name} PRIVATE
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")
  add_test(NAME ${name} COMMAND ${name})
  set_tests_properties(${name} PROPERTIES LABELS eh_setjmp TIMEOUT 300)
endfunction()
sc_add_eh_setjmp_variant(test_eh_setjmp COPTS -O2 -DSC_TSO=1)
sc_add_eh_setjmp_variant(test_eh_setjmp_ubsan
  COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
  LOPTS -fsanitize=undefined)

# ---- Fase 5 (auditoria P0-6/P1-6): fronteira FFI (sc_ffi_catch_guest), corpus SCSHREC1 e shadow
# execution (sc_shadow). Normal e UBSan, recompilando o runtime inteiro com as flags.
add_library(sc_shadow STATIC src/sc_shadow.cpp)
target_include_directories(sc_shadow PUBLIC include)
target_link_libraries(sc_shadow PUBLIC sc_runtime)
target_compile_options(sc_shadow PRIVATE ${SC_CXX_FLAGS} -Wpedantic)
function(sc_add_shadow_variant name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  add_executable(${name} tests/test_shadow.cpp src/sc_shadow.cpp ${SC_RT_ALL_SOURCES})
  target_include_directories(${name} PRIVATE include src)
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
  set_source_files_properties(tests/test_shadow.cpp src/sc_shadow.cpp TARGET_DIRECTORY ${name} PROPERTIES COMPILE_OPTIONS -Wpedantic)
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_compile_definitions(${name} PRIVATE
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")
  add_test(NAME ${name} COMMAND ${name})
  set_tests_properties(${name} PROPERTIES LABELS shadow TIMEOUT 300)
endfunction()
sc_add_shadow_variant(test_shadow COPTS -O2 -DSC_TSO=1)
sc_add_shadow_variant(test_shadow_ubsan
  COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
  LOPTS -fsanitize=undefined)

# ---- Fase 3, Etapa 3: shims do sistema (libSystem.B.dylib, libc++.1.dylib, imports de dado, D9) ----
# Mesmo fonte em arm64 (sc-runtime) e x86_64 (sc-oracle). Os .cpp de shims compilam com -Wpedantic.
set(SC_SHIMS_SOURCES
  src/shims/sc_shims_register.cpp
  src/shims/sc_shims_det.cpp
  src/shims/sc_shims_mem_str.cpp
  src/shims/sc_shims_math_fp.cpp
  src/shims/sc_shims_variadic.cpp
  src/shims/sc_shims_io_os.cpp
  src/shims/sc_shims_callbacks.cpp
  src/shims/sc_shims_mach.cpp
  src/shims/sc_shims_threads.cpp
  src/shims/sc_shims_cxx.cpp
  src/shims/sc_shims_data.cpp
  src/shims/sc_shims_gl_noop.cpp
  src/shims/sc_shims_platform.cpp)
set_source_files_properties(${SC_SHIMS_SOURCES} tests/test_shims.cpp PROPERTIES COMPILE_OPTIONS -Wpedantic)
set(SC_SHIMS_LIBS)
if(APPLE)
  list(APPEND SC_SHIMS_LIBS "-framework CoreFoundation")
endif()

add_library(sc_shims STATIC ${SC_SHIMS_SOURCES})
target_include_directories(sc_shims PUBLIC include PRIVATE src src/shims)
target_link_libraries(sc_shims PUBLIC sc_runtime ${SC_SHIMS_LIBS})
target_compile_options(sc_shims PRIVATE ${SC_CXX_FLAGS})

function(sc_add_shims_variant name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  add_executable(${name} tests/test_shims.cpp ${SC_SHIMS_SOURCES} ${SC_RT_ALL_SOURCES})
  target_include_directories(${name} PRIVATE include src src/shims)
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_link_libraries(${name} PRIVATE ${SC_SHIMS_LIBS})
  target_compile_definitions(${name} PRIVATE
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}"
    SC_TEST_PHASE0_DIR="${SC_REPO_ROOT}/out/phase0")
  add_test(NAME ${name} COMMAND ${name})
  set_tests_properties(${name} PROPERTIES LABELS shims TIMEOUT 300)
endfunction()
sc_add_shims_variant(test_shims COPTS -O2 -DSC_TSO=1)
sc_add_shims_variant(test_shims_ubsan
  COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
  LOPTS -fsanitize=undefined)

# ---- Fase 3, Etapa 4: GL no-op, plataforma headless (803/803 imports de função) e overrides D8 ------
# src/manual/ (overrides `manual` de overrides.toml) compila em arm64 (sc-runtime) e x86_64 (sc-oracle).
# O teste linka também src/recomp/oracle_overrides.cpp (gerado por `sc-recomp skeleton`) quando
# existir, para conferir que o ScLoader aceita g_sc_oracle_overrides; os tamanhos das funções vêm de
# out/phase1/symbols.sqlite (SQLite3 do sistema).
# sc_manual_sdl3.cpp: Canvas/EAWebKit/boot (Fase 4). Aqui sem SC_HAVE_SDL3 (Canvas headless); a variante
# com janela real (sc_manual_window, só arm64) fica em tools/sc_simcity_targets.cmake.
set(SC_MANUAL_SOURCES "${SC_REPO_ROOT}/src/manual/sc_manual_d8.cpp" "${SC_REPO_ROOT}/src/manual/sc_manual_sdl3.cpp")
set(SC_ORACLE_OVERRIDES_CPP "${SC_REPO_ROOT}/src/recomp/oracle_overrides.cpp")
set(SC_SYMBOLS_DB "${SC_REPO_ROOT}/out/phase1/symbols.sqlite" CACHE FILEPATH "symbols.sqlite gerado por sc-analyze index")
set_source_files_properties(${SC_MANUAL_SOURCES} tests/test_shims_headless.cpp PROPERTIES COMPILE_OPTIONS -Wpedantic)

add_library(sc_manual STATIC ${SC_MANUAL_SOURCES})
target_include_directories(sc_manual PUBLIC include "${SC_REPO_ROOT}/src/manual")
target_link_libraries(sc_manual PUBLIC sc_runtime)
target_compile_options(sc_manual PRIVATE ${SC_CXX_FLAGS})

find_package(SQLite3)
function(sc_add_shims_headless_variant name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  set(srcs tests/test_shims_headless.cpp ${SC_SHIMS_SOURCES} ${SC_RT_ALL_SOURCES} ${SC_MANUAL_SOURCES})
  set(defs
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}"
    SC_TEST_PHASE0_DIR="${SC_REPO_ROOT}/out/phase0"
    SC_TEST_OVERRIDES_TOML="${SC_REPO_ROOT}/overrides.toml"
    SC_TEST_SYMBOLS_DB="${SC_SYMBOLS_DB}")
  if(EXISTS "${SC_ORACLE_OVERRIDES_CPP}")
    list(APPEND srcs "${SC_ORACLE_OVERRIDES_CPP}")
    list(APPEND defs SC_TEST_HAVE_ORACLE_OVERRIDES=1)
  endif()
  add_executable(${name} ${srcs})
  target_include_directories(${name} PRIVATE include src src/shims "${SC_REPO_ROOT}/src/manual")
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_link_libraries(${name} PRIVATE ${SC_SHIMS_LIBS})
  if(SQLite3_FOUND)
    target_link_libraries(${name} PRIVATE SQLite3::SQLite3)
    list(APPEND defs SC_TEST_HAVE_SQLITE=1)
  endif()
  target_compile_definitions(${name} PRIVATE ${defs})
  add_test(NAME ${name} COMMAND ${name})
  set_tests_properties(${name} PROPERTIES LABELS shims_headless TIMEOUT 300)
endfunction()
sc_add_shims_headless_variant(test_shims_headless COPTS -O2 -DSC_TSO=1)
sc_add_shims_headless_variant(test_shims_headless_ubsan
  COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
  LOPTS -fsanitize=undefined)

# ---- Fase 2, Etapa 3/4: teste diferencial por instrução (D2) --------------------------------------
#   cargo run -p sc-recomp --release -- emit-insn-tests --out out/phase2   → insn_cases.bin + lifted_insns.cpp
#   out/build-x86_64/sc_insn_ref (x86_64 real: Linux Intel na CI; local sob Rosetta 2)  → ref_vectors.bin
#   out/build-arm64/sc_insn_verify_{tso1,tso0,ubsan}                                  → 0 divergência
# O runner só depende de tools/sc_insn_harness.h (compila fora deste CMake em Linux:
#   c++ -std=c++20 -O2 runtime/tools/sc_insn_ref.cpp -o sc_insn_ref).
set(SC_INSN_DIR "${SC_REPO_ROOT}/out/phase2" CACHE PATH "saída de sc-recomp emit-insn-tests e de sc_insn_ref")
set(SC_INSN_CASES "${SC_INSN_DIR}/insn_cases.bin")
set(SC_INSN_REF "${SC_INSN_DIR}/ref_vectors.bin")
set(SC_INSN_LIFTED "${SC_INSN_DIR}/lifted_insns.cpp")

if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64" OR (NOT CMAKE_OSX_ARCHITECTURES AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64"))
  add_executable(sc_insn_ref tools/sc_insn_ref.cpp)
  target_compile_options(sc_insn_ref PRIVATE -O2 ${SC_CXX_FLAGS})
  if(EXISTS "${SC_INSN_CASES}" AND EXISTS "${SC_INSN_REF}")
    # Determinismo: regerar os vetores de referência dá o mesmo arquivo byte a byte.
    add_test(NAME sc_insn_ref_determinismo
      COMMAND ${CMAKE_COMMAND}
        -DREF=$<TARGET_FILE:sc_insn_ref> -DCASES=${SC_INSN_CASES} -DEXPECTED=${SC_INSN_REF}
        -DOUT=${CMAKE_BINARY_DIR}/ref_vectors.bin -P ${CMAKE_CURRENT_SOURCE_DIR}/tools/sc_insn_ref_check.cmake)
    set_tests_properties(sc_insn_ref_determinismo PROPERTIES LABELS insn_diff TIMEOUT 1200)
  endif()
endif()

if(EXISTS "${SC_INSN_LIFTED}")
  function(sc_add_insn_verify_variant name)
    cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
    add_executable(${name} tools/sc_insn_verify.cpp ${SC_INSN_LIFTED} ${SC_RT_ALL_SOURCES})
    target_include_directories(${name} PRIVATE include src tools)
    target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
    target_link_options(${name} PRIVATE ${V_LOPTS})
    if(EXISTS "${SC_INSN_CASES}" AND EXISTS "${SC_INSN_REF}")
      add_test(NAME ${name} COMMAND ${name} --cases ${SC_INSN_CASES} --ref ${SC_INSN_REF} --label ${name})
      set_tests_properties(${name} PROPERTIES LABELS insn_diff TIMEOUT 1800)
    endif()
  endfunction()
  sc_add_insn_verify_variant(sc_insn_verify_tso1 COPTS -O3 -DSC_TSO=1)
  sc_add_insn_verify_variant(sc_insn_verify_tso0 COPTS -O3 -DSC_TSO=0)
  sc_add_insn_verify_variant(sc_insn_verify_ubsan
    COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
    LOPTS -fsanitize=undefined)
endif()

# ---- Fase 2, Etapa 4/4: prova de conceito com 20 funções puras reais (D9) -------------------------
#   cargo run -p sc-recomp --release -- lift --transitive --table sc_poc20_lifted_fns \
#       --addrs <as 20 de tools/sc_poc20_common.h> --out out/phase2/poc20_lifted.cpp
#   out/build-x86_64/sc_poc20_oracle --out out/phase2/poc20_ref.bin   (__text original sob Rosetta 2)
#   Alternativa sem a Rosetta do macOS: o mesmo oráculo (Linux, -static) sob qemu-x86_64 10.0 com
#   tools/qemu-sse-sdm.patch (regra SSE de 2 NaN e FTZ após arredondamento do SDM 4.8.3.5/10.2.3.3,
#   os dois TODOs do próprio QEMU). Não use a Rosetta do Linux (OrbStack/Docker): ela devolve o
#   NaN padrão do ARM (0x7FC00000) e dá prioridade ao SNaN, fora do SDM.
#   out/build-arm64/sc_poc20_verify_{tso1,tso0,ubsan} --ref out/phase2/poc20_ref.bin → 0 divergência
# Imagem, arena e pilha guest nos mesmos hints (>= 0x8000000000) nos dois processos.
set(SC_POC20_LIFTED "${SC_INSN_DIR}/poc20_lifted.cpp")
set(SC_POC20_REF "${SC_INSN_DIR}/poc20_ref.bin")
if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64" OR (NOT CMAKE_OSX_ARCHITECTURES AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64"))
  set(SC_POC20_X86_64 ON)
else()
  set(SC_POC20_X86_64 OFF)
endif()

if(SC_POC20_X86_64)
  add_executable(sc_poc20_oracle tools/sc_poc20_oracle.cpp)
  target_include_directories(sc_poc20_oracle PRIVATE tools)
  target_link_libraries(sc_poc20_oracle PRIVATE sc_runtime)
  target_compile_options(sc_poc20_oracle PRIVATE -O2 ${SC_CXX_FLAGS})
  if(EXISTS "${SC_POC20_REF}")
    # Determinismo do oráculo: regerar poc20_ref.bin dá o mesmo arquivo byte a byte.
    add_test(NAME sc_poc20_oracle_determinismo
      COMMAND ${CMAKE_COMMAND}
        -DORACLE=$<TARGET_FILE:sc_poc20_oracle> -DBIN=${SC_BINARY_PATH} -DFIXUPS=${SC_FIXUPS_PATH}
        -DEXPECTED=${SC_POC20_REF} -DOUT=${CMAKE_BINARY_DIR}/poc20_ref.bin
        -P ${CMAKE_CURRENT_SOURCE_DIR}/tools/sc_poc20_ref_check.cmake)
    set_tests_properties(sc_poc20_oracle_determinismo PROPERTIES LABELS poc20 TIMEOUT 1800)
  endif()
endif()

# O verificador é o lado arm64 (alvo primário); o x86_64 é o lado do oráculo.
if(EXISTS "${SC_POC20_LIFTED}" AND NOT SC_POC20_X86_64)
  function(sc_add_poc20_verify_variant name)
    cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
    add_executable(${name} tools/sc_poc20_verify.cpp ${SC_POC20_LIFTED} ${SC_RT_ALL_SOURCES})
    target_include_directories(${name} PRIVATE include src tools)
    target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_CXX_FLAGS};${V_COPTS}>")
    # O código levantado compila também com -Wpedantic (como em lifted_insns.cpp).
    set_source_files_properties(${SC_POC20_LIFTED} TARGET_DIRECTORY ${name} PROPERTIES COMPILE_OPTIONS -Wpedantic)
    target_link_options(${name} PRIVATE ${V_LOPTS})
    if(EXISTS "${SC_POC20_REF}")
      add_test(NAME ${name} COMMAND ${name} --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH}
               --ref ${SC_POC20_REF} --label ${name})
      set_tests_properties(${name} PROPERTIES LABELS poc20 TIMEOUT 1800)
    endif()
  endfunction()
  sc_add_poc20_verify_variant(sc_poc20_verify_tso1 COPTS -O3 -DSC_TSO=1)
  sc_add_poc20_verify_variant(sc_poc20_verify_tso0 COPTS -O3 -DSC_TSO=0)
  sc_add_poc20_verify_variant(sc_poc20_verify_ubsan
    COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
    LOPTS -fsanitize=undefined)
  if(EXISTS "${SC_POC20_REF}")
    # Autoteste do comparador: com um resultado adulterado de propósito o verificador tem de falhar.
    add_test(NAME sc_poc20_verify_mutacao
      COMMAND sc_poc20_verify_tso1 --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH}
              --ref ${SC_POC20_REF} --label mutacao --mutate 5:1234 --only 5 --max-diag 1)
    set_tests_properties(sc_poc20_verify_mutacao PROPERTIES LABELS poc20 WILL_FAIL TRUE TIMEOUT 600)
  endif()
endif()

# ---- Fase 3, Etapa 1: rcpss/rcpps/rsqrtss/rsqrtps (D2) ---------------------------------------------
# A referência é a Rosetta 2, medida uma vez sobre as 2^32 entradas × 4 modos de MXCSR:
#   out/build-x86_64/sc_rcp_rsqrt_measure --measure --out runtime/include/sc_rcp_rsqrt_lut_data.h
# (sob Rosetta 2; o próprio --measure prova 0 divergência do modelo gerado). Até lá o header é o
# placeholder analítico (`--analytic`, SC_RCP_LUT_SOURCE = "analytic_sdm_placeholder"), que roda em
# qualquer arquitetura e é conferido aqui byte a byte. Com a tabela medida, o x86_64 ganha o teste
# --verify-runtime (runtime compilado × hardware, 2^32 × 4).
add_executable(sc_rcp_rsqrt_measure tools/sc_rcp_rsqrt_measure.cpp)
target_include_directories(sc_rcp_rsqrt_measure PRIVATE include)
target_compile_options(sc_rcp_rsqrt_measure PRIVATE -O2 -Wpedantic ${SC_CXX_FLAGS})
file(STRINGS include/sc_rcp_rsqrt_lut_data.h SC_RCP_LUT_SOURCE_LINE REGEX "^#define SC_RCP_LUT_SOURCE ")
if(SC_RCP_LUT_SOURCE_LINE MATCHES "analytic_sdm_placeholder")
  add_test(NAME sc_rcp_rsqrt_lut_analytic_determinismo
    COMMAND ${CMAKE_COMMAND}
      -DTOOL=$<TARGET_FILE:sc_rcp_rsqrt_measure>
      -DEXPECTED=${CMAKE_CURRENT_SOURCE_DIR}/include/sc_rcp_rsqrt_lut_data.h
      -DOUT=${CMAKE_BINARY_DIR}/sc_rcp_rsqrt_lut_data.h
      -P ${CMAKE_CURRENT_SOURCE_DIR}/tools/sc_rcp_rsqrt_check.cmake)
  set_tests_properties(sc_rcp_rsqrt_lut_analytic_determinismo PROPERTIES LABELS rcp_rsqrt TIMEOUT 120)
elseif(SC_POC20_X86_64)
  add_test(NAME sc_rcp_rsqrt_verify_runtime COMMAND sc_rcp_rsqrt_measure --verify-runtime)
  set_tests_properties(sc_rcp_rsqrt_verify_runtime PROPERTIES LABELS rcp_rsqrt TIMEOUT 7200)
endif()

# ---- Fase 5 (verificação): cobertura de funções SEM TSan (SC_COV=ON; P2-1 da auditoria adversária) --------
#   cmake -S runtime -B out/build-cov -DCMAKE_OSX_ARCHITECTURES=arm64 -DSC_COV=ON
#   cmake --build out/build-cov --target sc_headless sc_simcity
#   SC_COV_OUT=cov.txt out/build-cov/sc_headless --stage ecogame …   →   runtime/tools/sc_cov_report.py
# A variante recompila src/recomp inteiro como o alvo `sc_recomp_game` (os .cmake de sc_headless/sc_simcity
# preferem esse alvo à libsc_recomp_game.a de out/phase3/recomp-build), com as flags do código gerado (D2) +
# -fsanitize-coverage=func,trace-pc-guard,pc-table (um guard na entrada de cada função) e
# -fno-inline-functions (as nativas `static` do --native-sig não são `inline`: cada função guest mantém o
# próprio guard; os helpers `inline` do runtime continuam inline). sc_cov.cpp (sem cobertura) faz a contagem.
add_library(sc_cov STATIC src/sc_cov.cpp)
target_include_directories(sc_cov PUBLIC include)
target_compile_options(sc_cov PRIVATE -O2 ${SC_CXX_FLAGS})
option(SC_COV "Variante de cobertura de funções (src/recomp com -fsanitize-coverage, sem TSan)" OFF)
if(SC_COV)
  if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64")
    message(FATAL_ERROR "SC_COV=ON só faz sentido no build arm64 (código levantado)")
  endif()
  file(GLOB_RECURSE SC_COV_RECOMP_SOURCES CONFIGURE_DEPENDS "${SC_REPO_ROOT}/src/recomp/*.cpp")
  list(LENGTH SC_COV_RECOMP_SOURCES _sc_cov_n)
  message(STATUS "SC_COV: ${_sc_cov_n} fontes de src/recomp instrumentadas")
  add_library(sc_recomp_game STATIC ${SC_COV_RECOMP_SOURCES})
  target_include_directories(sc_recomp_game PRIVATE include)
  target_compile_options(sc_recomp_game PRIVATE -O2 -g0 -DSC_TSO=1 -Wpedantic ${SC_CXX_FLAGS}
    -fsanitize-coverage=func,trace-pc-guard,pc-table -fno-inline-functions)
endif()

include(tools/sc_headless_targets.cmake)
include(tools/sc_gl_real_targets.cmake)
include(tools/sc_audio_sdl3_targets.cmake)
include(tools/sc_ui_overlay_targets.cmake)
include(tools/sc_simcity_targets.cmake)
include(tools/sc_diff_fn_targets.cmake)

if(SC_COV)
  # pc → símbolo → objeto: o link map (-Wl,-map) é o que runtime/tools/sc_cov_report.py usa.
  foreach(_t sc_headless sc_simcity)
    if(TARGET ${_t})
      target_link_libraries(${_t} PRIVATE sc_cov)
      target_link_options(${_t} PRIVATE "-Wl,-map,${CMAKE_BINARY_DIR}/${_t}.map")
    endif()
  endforeach()
endif()

# ---- Onda 2A (C3, auditoria P0-2): --stage scgame — o jogo completo (camada SC::) headless nos dois lados ----
# Regressão curta (40 trocas de buffer, cidade do gate da Fase 3): os MESMOS fatos em arm64 (levantado) e no
# oráculo x86_64 (Rosetta 2). O gate completo (várias cidades, 300+ frames, cobertura, repetição) é
# tools/sc_scgame_gate.sh. --scgame-dir em /tmp com caminhos de mesmo comprimento nos dois lados (o comprimento
# do caminho da userdata entra no estado do jogo; o diretório é recriado a cada rodada).
set(SC_SCGAME_EXPECT
  "scgame.main_rc=0"
  "scgame.city_load=pedido: template 273, região → 1º box UID 1026 (índice 1) → jogo 1, box 2, ClaimBox rc 0, RequestLoadRegionGameOffline aceito"
  "scgame.frame.000020=app=1 gamemode=1 city=1 ui_loading=0 ui_finalized=1 simticks=4 unit_slots=70 valid_units=68 save_bytes=244232 save_sha256=e5702fba0554d3230e5e1dd0e665adc34844118d59cc1e362107603adc7a519b"
  "scgame.frame.000040=app=1 gamemode=1 city=1 ui_loading=0 ui_finalized=1 simticks=4 unit_slots=70 valid_units=68 save_bytes=244232 save_sha256=e5702fba0554d3230e5e1dd0e665adc34844118d59cc1e362107603adc7a519b"
  "scgame.game_swaps=40 (fora da thread principal: 0)"
  "result=ok")
foreach(_t sc_headless sc_oracle_headless)
  if(TARGET ${_t} AND EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}" AND EXISTS "${SC_TEST_CITY}")
    if(_t STREQUAL "sc_headless")
      set(_wd "/tmp/sc_ctest_scg_a64/ud")
    else()
      set(_wd "/tmp/sc_ctest_scg_x64/ud")
    endif()
    set(_args --stage scgame --deterministic --quiet --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH} --data-dir ${SC_DATA_DIR}
        --city ${SC_TEST_CITY} --frames 40 --checkpoint-every 20 --scgame-dir ${_wd}
        --out-dir ${CMAKE_CURRENT_BINARY_DIR}/headless-${_t}-scgame)
    list(JOIN _args "|" _args)
    list(JOIN SC_SCGAME_EXPECT "|" _expect)
    add_test(NAME ${_t}_scgame
             COMMAND ${CMAKE_COMMAND} "-DCMD=$<TARGET_FILE:${_t}>|${_args}" "-DEXPECT=${_expect}" -P ${SC_HEADLESS_CHECK})
    set_tests_properties(${_t}_scgame PROPERTIES LABELS "headless;scgame" TIMEOUT 1200)
  endif()
endforeach()
