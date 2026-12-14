# sc_audio_sdl3_targets.cmake — Fase 4 (D8): áudio Wwise → SDL3 (3.4.x, /opt/homebrew por padrão).
#
# Integração (dono de runtime/CMakeLists.txt), no fim do arquivo, depois de sc_shims:
#
#   include(tools/sc_audio_sdl3_targets.cmake)
#
# Também funciona sozinho a partir de um projeto de rascunho (só precisa dos caminhos):
#
#   cmake_minimum_required(VERSION 3.20)
#   project(scratch C CXX ASM)
#   enable_testing()
#   include(<repo>/runtime/tools/sc_audio_sdl3_targets.cmake)
#
# Alvos:
#   sc_audio_sdl3          biblioteca estática (sc_shims_audio_sdl3.cpp), se o alvo sc_shims existir
#   test_audio_sdl3        -O2 -DSC_TSO=1                 (ctest, label audio_sdl3)
#   test_audio_sdl3_ubsan  -O1 UBSan                      (ctest, label audio_sdl3)
#   test_audio_sdl3_tsan   -O1 TSan (thread de áudio × principal; fora do ctest por padrão:
#                          -DSC_AUDIO_SDL3_TSAN_CTEST=ON para incluir)
# Os testes recompilam runtime + shims inteiros com as próprias flags (como as outras variantes) e
# compilam com -std=c++20 -Wall -Wextra -Wpedantic -Werror.

set(SC_AUDIO_SDL3_TOOLS_DIR "${CMAKE_CURRENT_LIST_DIR}")
get_filename_component(SC_AUDIO_SDL3_RT_DIR "${SC_AUDIO_SDL3_TOOLS_DIR}/.." ABSOLUTE)
if(NOT DEFINED SC_REPO_ROOT)
  get_filename_component(SC_REPO_ROOT "${SC_AUDIO_SDL3_RT_DIR}/.." ABSOLUTE)
endif()
if(NOT DEFINED SC_BINARY_PATH)
  set(SC_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub" CACHE FILEPATH "SimCitysub original")
endif()
if(NOT DEFINED SC_FIXUPS_PATH)
  set(SC_FIXUPS_PATH "${SC_REPO_ROOT}/out/phase1/fixups.bin" CACHE FILEPATH "fixups.bin gerado por sc-analyze index")
endif()
if(NOT DEFINED CMAKE_CXX_STANDARD)
  set(CMAKE_CXX_STANDARD 20)
  set(CMAKE_CXX_STANDARD_REQUIRED ON)
  set(CMAKE_CXX_EXTENSIONS OFF)
endif()
set(SC_AUDIO_SDL3_FLAGS -fno-strict-aliasing -fwrapv -ffp-contract=off -Wall -Wextra -Wpedantic -Werror)

# ---- SDL3 ----------------------------------------------------------------------------------------
if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64")
  message(STATUS "sc_audio_sdl3: build x86_64 — áudio SDL3 omitido (SDL3 Homebrew só arm64)")
  return()
endif()
set(SC_SDL3_PREFIX "/opt/homebrew" CACHE PATH "prefixo da instalação do SDL3")
if(NOT TARGET SDL3::SDL3)
  find_package(SDL3 3.2 CONFIG QUIET HINTS "${SC_SDL3_PREFIX}" "${SC_SDL3_PREFIX}/lib/cmake/SDL3")
endif()
if(NOT TARGET SDL3::SDL3)
  message(STATUS "sc_audio_sdl3: SDL3 não encontrado (SC_SDL3_PREFIX=${SC_SDL3_PREFIX}) — alvos de áudio SDL3 não criados")
  return()
endif()
message(STATUS "sc_audio_sdl3: SDL3 ${SDL3_VERSION}")

set(SC_AUDIO_SDL3_SRC "${SC_AUDIO_SDL3_RT_DIR}/src/shims/sc_shims_audio_sdl3.cpp")
set(SC_AUDIO_SDL3_TEST "${SC_AUDIO_SDL3_RT_DIR}/tests/test_audio_sdl3.cpp")

# Fontes do runtime/shims (as mesmas listas de runtime/CMakeLists.txt quando incluído de lá).
if(DEFINED SC_RT_ALL_SOURCES AND DEFINED SC_SHIMS_SOURCES)
  set(_sc_as_rt "")
  foreach(_s ${SC_RT_ALL_SOURCES} ${SC_SHIMS_SOURCES})
    if(IS_ABSOLUTE "${_s}")
      list(APPEND _sc_as_rt "${_s}")
    else()
      list(APPEND _sc_as_rt "${SC_AUDIO_SDL3_RT_DIR}/${_s}")
    endif()
  endforeach()
else()
  set(_sc_as_rt)
  foreach(_s src/sc_runtime.cpp src/sc_eh.cpp src/sc_setjmp.cpp src/sc_eh_register.cpp src/sc_loader.cpp
             src/sc_recomp_support.cpp src/sc_oracle_bridge.S
             src/shims/sc_shims_register.cpp src/shims/sc_shims_det.cpp src/shims/sc_shims_mem_str.cpp
             src/shims/sc_shims_math_fp.cpp src/shims/sc_shims_variadic.cpp src/shims/sc_shims_io_os.cpp
             src/shims/sc_shims_callbacks.cpp src/shims/sc_shims_mach.cpp src/shims/sc_shims_threads.cpp
             src/shims/sc_shims_cxx.cpp src/shims/sc_shims_data.cpp src/shims/sc_shims_gl_noop.cpp
             src/shims/sc_shims_platform.cpp)
    list(APPEND _sc_as_rt "${SC_AUDIO_SDL3_RT_DIR}/${_s}")
  endforeach()
endif()
set(SC_AUDIO_SDL3_LIBS SDL3::SDL3)
if(APPLE)
  list(APPEND SC_AUDIO_SDL3_LIBS "-framework CoreFoundation")
endif()

# ---- biblioteca (para o executável com janela da Etapa 4D) ---------------------------------------
if(TARGET sc_shims AND NOT TARGET sc_audio_sdl3)
  add_library(sc_audio_sdl3 STATIC "${SC_AUDIO_SDL3_SRC}")
  target_include_directories(sc_audio_sdl3 PUBLIC "${SC_AUDIO_SDL3_RT_DIR}/include"
                             PRIVATE "${SC_AUDIO_SDL3_RT_DIR}/src" "${SC_AUDIO_SDL3_RT_DIR}/src/shims")
  target_link_libraries(sc_audio_sdl3 PUBLIC sc_shims ${SC_AUDIO_SDL3_LIBS})
  target_compile_options(sc_audio_sdl3 PRIVATE ${SC_AUDIO_SDL3_FLAGS})
endif()

# ---- testes --------------------------------------------------------------------------------------
option(SC_AUDIO_SDL3_TSAN_CTEST "inclui test_audio_sdl3_tsan no ctest" OFF)
function(sc_add_audio_sdl3_test name)
  cmake_parse_arguments(V "NOCTEST" "" "COPTS;LOPTS" ${ARGN})
  add_executable(${name} "${SC_AUDIO_SDL3_TEST}" "${SC_AUDIO_SDL3_SRC}" ${_sc_as_rt})
  target_include_directories(${name} PRIVATE "${SC_AUDIO_SDL3_RT_DIR}/include" "${SC_AUDIO_SDL3_RT_DIR}/src"
                             "${SC_AUDIO_SDL3_RT_DIR}/src/shims")
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_AUDIO_SDL3_FLAGS};${V_COPTS}>")
  target_link_options(${name} PRIVATE ${V_LOPTS})
  target_link_libraries(${name} PRIVATE ${SC_AUDIO_SDL3_LIBS})
  target_compile_definitions(${name} PRIVATE
    SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
    SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}"
    SC_TEST_PHASE0_DIR="${SC_REPO_ROOT}/out/phase0")
  if(NOT V_NOCTEST AND EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}")
    add_test(NAME ${name} COMMAND ${name})
    set_tests_properties(${name} PROPERTIES LABELS audio_sdl3 TIMEOUT 300)
  endif()
endfunction()

if(NOT TARGET test_audio_sdl3)
  sc_add_audio_sdl3_test(test_audio_sdl3 COPTS -O2 -DSC_TSO=1)
  sc_add_audio_sdl3_test(test_audio_sdl3_ubsan
    COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1
    LOPTS -fsanitize=undefined)
  if(SC_AUDIO_SDL3_TSAN_CTEST)
    set(_sc_tsan_flag "")
  else()
    set(_sc_tsan_flag NOCTEST)
  endif()
  sc_add_audio_sdl3_test(test_audio_sdl3_tsan ${_sc_tsan_flag}
    COPTS -O1 -g -fsanitize=thread -DSC_TSO=1
    LOPTS -fsanitize=thread)
endif()
