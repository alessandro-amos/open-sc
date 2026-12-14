# sc_headless_targets.cmake — Fase 3: harnesses headless (incluir no fim de runtime/CMakeLists.txt,
# depois de sc_loader/sc_runtime/sc_shims/sc_manual e de SC_REPO_ROOT/SC_BINARY_PATH/SC_FIXUPS_PATH):
#
#   include(tools/sc_headless_targets.cmake)
#
#   arm64:  sc_headless          código levantado (libsc_recomp_game.a de out/phase3/recomp-build/build.sh)
#   x86_64: sc_oracle_headless   __text original sob Rosetta 2 (D9) + src/recomp/oracle_overrides.cpp
#
#   out/build-arm64/sc_headless --stage ecogame --deterministic --city <x.egb> --ticks 1000 --out-dir out/phase3/headless-arm64
#   out/build-x86_64/sc_oracle_headless (mesmos argumentos) --out-dir out/phase3/headless-x86_64
#   diff <(grep -v '^perf' …/sc_headless_summary.tsv) <(grep -v '^perf' …/sc_oracle_headless_summary.tsv)
#   runtime/tools/sc_phase3_gate.sh   (gate completo: oráculo×oráculo, arm64×oráculo 0x1F80 e 0x9F80)
#
# Fonte compartilhada: tools/sc_headless_common.h (CLI, carga, shims, 374 __mod_init_func, estágios).

set(SC_HEADLESS_DIR "${CMAKE_CURRENT_LIST_DIR}")
get_filename_component(SC_HEADLESS_RUNTIME_DIR "${SC_HEADLESS_DIR}/.." ABSOLUTE)
if(NOT DEFINED SC_REPO_ROOT)
  get_filename_component(SC_REPO_ROOT "${SC_HEADLESS_RUNTIME_DIR}/.." ABSOLUTE)
endif()
if(NOT DEFINED SC_CXX_FLAGS)
  set(SC_CXX_FLAGS -fno-strict-aliasing -fwrapv -ffp-contract=off -Wall -Wextra -Werror)
endif()
foreach(_t sc_loader sc_runtime sc_shims sc_manual)
  if(NOT TARGET ${_t})
    message(FATAL_ERROR "sc_headless_targets.cmake: alvo ${_t} não definido (inclua depois dele)")
  endif()
endforeach()

set(SC_HEADLESS_INCLUDES
  "${SC_HEADLESS_RUNTIME_DIR}/include"
  "${SC_HEADLESS_RUNTIME_DIR}/src"          # sc_oracle_bridge.h (privado do loader)
  "${SC_HEADLESS_RUNTIME_DIR}/src/shims"
  "${SC_REPO_ROOT}/src/manual"
  "${SC_HEADLESS_DIR}")
set(SC_HEADLESS_COPTS -O2 -Wpedantic ${SC_CXX_FLAGS})
set(SC_HEADLESS_LIBS sc_manual sc_shims sc_runtime sc_loader)
if(APPLE)
  list(APPEND SC_HEADLESS_LIBS "-framework CoreFoundation")
endif()

# ---- regressão do boot headless no ctest (fatos determinísticos; os mesmos valores nos dois lados) ----
set(SC_DATA_DIR "/Applications/SimCity.app/Contents/Resources/SimCityData" CACHE PATH "SimCityData do bundle")
set(SC_TEST_CITY "${SC_DATA_DIR}/Cities/city_1_1949944732_134646509_4226517216.egb"
    CACHE FILEPATH "cidade do teste de regressão --stage ecogame (gate da Fase 3)")
set(SC_HEADLESS_CHECK "${SC_HEADLESS_DIR}/sc_headless_check.cmake")
# dbpf: 64 primeiros registros de SimCity_App.package (DBPF 3.0, 2.487 chaves)
set(SC_HEADLESS_DBPF_ARGS --stage dbpf --max-records 64 --deterministic --quiet --data-dir ${SC_DATA_DIR})
set(SC_HEADLESS_DBPF_EXPECT
  "dbpf.keys=2487"
  "dbpf.keys_sha256=ac3827bc4b912c817125ccd9f0a284e2e3f02826768f029d936f4112d040ff14"
  "dbpf.records_read=64/64 (falhas 0)"
  "dbpf.bytes=6741483"
  "dbpf.data_sha256=1386d0d65cad9ec2a411c6dbc9d19e17ae2aeba4e51a7cece02aa5be2cf561a2"
  "result=ok")
# ecogame: B7 (InitGameVersions sobre SimCityUserData/EcoGame) + LoadGame + 10 ticks; saves de WriteInternal
set(SC_HEADLESS_ECOGAME_ARGS --stage ecogame --deterministic --quiet --data-dir ${SC_DATA_DIR}
    --city ${SC_TEST_CITY} --ticks 10 --checkpoint-every 5)
set(SC_HEADLESS_ECOGAME_EXPECT
  "ecogame.game_versions=base=1 dlc=25"
  "ecogame.loaded.simticks=206"
  "ecogame.loaded.valid_unit_slots=497"
  "checkpoint.000000=simticks=206 bytes=63602 sha256=5e34379c4ae496e78f67520983b21b585ebcacae8409037ac14c1427ae5a74d7"
  "checkpoint.000005=simticks=211 bytes=63609 sha256=98c46465b4be0a5172ddb9741e95fe29da3b645a8edeb25b3b363a7fc2791ae4"
  "checkpoint.000010=simticks=216 bytes=63609 sha256=b2afb40c4b091858a3fa6e6b369f05555344a2f7da229d94ae0b7439f0ab5ad6"
  "ecogame.final.simticks=216"
  "ecogame.final.mxcsr_control=0x1F80"
  "result=ok")
# sc_headless_add_regression(<prefixo> <alvo>): <prefixo>_dbpf e <prefixo>_ecogame
function(sc_headless_add_regression prefix tgt)
  if(NOT (EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}" AND EXISTS "${SC_DATA_DIR}/SimCity_App.package"))
    return()
  endif()
  # Listas viajam com '|' no lugar de ';' (add_test separaria os argumentos); o script desfaz.
  set(common --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH})
  list(JOIN SC_HEADLESS_DBPF_ARGS "|" dbpf_args)
  list(JOIN SC_HEADLESS_DBPF_EXPECT "|" dbpf_expect)
  list(JOIN SC_HEADLESS_ECOGAME_ARGS "|" eco_args)
  list(JOIN SC_HEADLESS_ECOGAME_EXPECT "|" eco_expect)
  list(JOIN common "|" common)
  add_test(NAME ${prefix}_dbpf
           COMMAND ${CMAKE_COMMAND} "-DCMD=$<TARGET_FILE:${tgt}>|${dbpf_args}|${common}"
                   "-DEXPECT=${dbpf_expect}" -P ${SC_HEADLESS_CHECK})
  set_tests_properties(${prefix}_dbpf PROPERTIES LABELS headless TIMEOUT 600)
  if(EXISTS "${SC_TEST_CITY}")
    set(od "${CMAKE_CURRENT_BINARY_DIR}/headless-${prefix}-ecogame")
    add_test(NAME ${prefix}_ecogame
             COMMAND ${CMAKE_COMMAND} "-DCMD=$<TARGET_FILE:${tgt}>|${eco_args}|${common}|--out-dir|${od}"
                     "-DEXPECT=${eco_expect}" -P ${SC_HEADLESS_CHECK})
    set_tests_properties(${prefix}_ecogame PROPERTIES LABELS headless TIMEOUT 900)
  endif()
endfunction()

if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64" OR (NOT CMAKE_OSX_ARCHITECTURES AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64"))
  set(SC_HEADLESS_X86_64 ON)
else()
  set(SC_HEADLESS_X86_64 OFF)
endif()

if(NOT SC_HEADLESS_X86_64)
  # ---- sc_headless (arm64): precisa da libsc_recomp_game.a (tabelas geradas + 128.474 funções) ----
  set(SC_RECOMP_GAME_LIB "${SC_REPO_ROOT}/out/phase3/recomp-build/libsc_recomp_game.a"
      CACHE FILEPATH "libsc_recomp_game.a (out/phase3/recomp-build/build.sh)")
  if(TARGET sc_recomp_game)
    set(_sc_recomp_game sc_recomp_game)
  elseif(EXISTS "${SC_RECOMP_GAME_LIB}")
    set(_sc_recomp_game "${SC_RECOMP_GAME_LIB}")
  else()
    set(_sc_recomp_game "")
    message(STATUS "sc_headless: ${SC_RECOMP_GAME_LIB} ausente — alvo não criado (rode out/phase3/recomp-build/build.sh)")
  endif()
  if(_sc_recomp_game)
    add_executable(sc_headless "${SC_HEADLESS_DIR}/sc_headless.cpp")
    target_include_directories(sc_headless PRIVATE ${SC_HEADLESS_INCLUDES})
    target_compile_options(sc_headless PRIVATE ${SC_HEADLESS_COPTS})
    # ld64 revarre os arquivos estáticos: a ordem não importa para as dependências cíclicas
    # (código levantado ↔ sc_manual ↔ sc_runtime).
    target_link_libraries(sc_headless PRIVATE ${_sc_recomp_game} ${SC_HEADLESS_LIBS})
    set_property(TARGET sc_headless APPEND PROPERTY LINK_DEPENDS "${SC_RECOMP_GAME_LIB}")
    set(SC_RUST_FFI_LIB "${SC_REPO_ROOT}/target/release/libsc_ffi.a")
    set(SC_RUST_REFPACK_LIB "${SC_REPO_ROOT}/target/release/libsc_refpack.a")
    if(EXISTS "${SC_RUST_FFI_LIB}")
      target_link_libraries(sc_headless PRIVATE "${SC_RUST_FFI_LIB}")
      set_property(TARGET sc_headless APPEND PROPERTY LINK_DEPENDS "${SC_RUST_FFI_LIB}")
    elseif(EXISTS "${SC_RUST_REFPACK_LIB}")
      target_link_libraries(sc_headless PRIVATE "${SC_RUST_REFPACK_LIB}")
      set_property(TARGET sc_headless APPEND PROPERTY LINK_DEPENDS "${SC_RUST_REFPACK_LIB}")
    endif()
    if(EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}")
      add_test(NAME sc_headless_init
               COMMAND sc_headless --stage init --deterministic --quiet --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH})
      set_tests_properties(sc_headless_init PROPERTIES LABELS headless TIMEOUT 600)
    endif()
    sc_headless_add_regression(sc_headless sc_headless)
  endif()
else()
  # ---- sc_oracle_headless (x86_64, Rosetta 2): __text original + overrides `manual` ----
  set(_sc_oracle_srcs "${SC_HEADLESS_DIR}/sc_oracle_headless.cpp")
  if(NOT DEFINED SC_ORACLE_OVERRIDES_CPP)
    set(SC_ORACLE_OVERRIDES_CPP "${SC_REPO_ROOT}/src/recomp/oracle_overrides.cpp")
  endif()
  if(EXISTS "${SC_ORACLE_OVERRIDES_CPP}")
    list(APPEND _sc_oracle_srcs "${SC_ORACLE_OVERRIDES_CPP}")
    add_executable(sc_oracle_headless ${_sc_oracle_srcs})
    target_include_directories(sc_oracle_headless PRIVATE ${SC_HEADLESS_INCLUDES})
    target_compile_options(sc_oracle_headless PRIVATE ${SC_HEADLESS_COPTS})
    target_link_libraries(sc_oracle_headless PRIVATE ${SC_HEADLESS_LIBS})
    # Mesmos fatos esperados do lado arm64: o ctest x86_64 (Rosetta 2) confere o oráculo contra as
    # constantes que o código levantado também precisa reproduzir. O gate completo (1.000 ticks,
    # 0x1F80/0x9F80) é tools/sc_phase3_gate.sh.
    sc_headless_add_regression(sc_oracle_headless sc_oracle_headless)
  else()
    message(STATUS "sc_oracle_headless: ${SC_ORACLE_OVERRIDES_CPP} ausente — alvo não criado (rode sc-recomp emit)")
  endif()
endif()
