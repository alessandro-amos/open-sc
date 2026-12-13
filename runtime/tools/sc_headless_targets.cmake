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
    if(EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}")
      add_test(NAME sc_headless_init
               COMMAND sc_headless --stage init --deterministic --quiet --bin ${SC_BINARY_PATH} --fixups ${SC_FIXUPS_PATH})
      set_tests_properties(sc_headless_init PROPERTIES LABELS headless TIMEOUT 600)
    endif()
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
    # Sem teste automático: executar x86_64 exige Rosetta 2 e é disparado manualmente.
  else()
    message(STATUS "sc_oracle_headless: ${SC_ORACLE_OVERRIDES_CPP} ausente — alvo não criado (rode sc-recomp emit)")
  endif()
endif()
