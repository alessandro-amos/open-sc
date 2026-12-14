# sc_gl_real_targets.cmake — Fase 4 (D8): passthrough OpenGL real (SDL3 + OpenGL.framework, arm64).
#
#   alvo sc_shims_gl_real   biblioteca: src/shims/sc_shims_gl_real.cpp (337/337 imports de OpenGL)
#   alvo test_gl_real       teste na GPU (janela SDL3 oculta, contexto 3.2 Core; ctest label gl_real)
#
# Três modos de uso:
#   1. include(tools/sc_gl_real_targets.cmake) no fim de runtime/CMakeLists.txt (depois de
#      sc_loader/sc_runtime/sc_shims e de SC_REPO_ROOT/SC_BINARY_PATH/SC_FIXUPS_PATH): reaproveita os
#      alvos existentes.
#   2. include() num projeto qualquer sem esses alvos: monta as dependências (loader, runtime, shims)
#      a partir das fontes de runtime/ com as mesmas flags (D2).
#   3. Script, sem tocar no CMakeLists.txt do runtime — gera um projeto scratch, compila e roda:
#        cmake -P runtime/tools/sc_gl_real_targets.cmake            # em /tmp/sc-gl-real-build
#        cmake -DSC_GL_REAL_BUILD_DIR=/outro/dir -P runtime/tools/sc_gl_real_targets.cmake
#
# SDL3: find_package(SDL3 CONFIG) (Homebrew: /opt/homebrew/lib/cmake/SDL3) ou pkg-config `sdl3`.
# OpenGL: -framework OpenGL do sistema (os pontos de entrada gl* são resolvidos por dlsym em runtime;
# o framework é linkado pelos CGL* e para garantir a carga).

get_filename_component(_SC_GLR_TOOLS_DIR "${CMAKE_CURRENT_LIST_DIR}" ABSOLUTE)
get_filename_component(_SC_GLR_RUNTIME_DIR "${_SC_GLR_TOOLS_DIR}/.." ABSOLUTE)
get_filename_component(_SC_GLR_REPO_ROOT "${_SC_GLR_RUNTIME_DIR}/.." ABSOLUTE)

# ---- modo 3: script ------------------------------------------------------------------------------------
if(CMAKE_SCRIPT_MODE_FILE)
  if(NOT DEFINED SC_GL_REAL_BUILD_DIR)
    set(SC_GL_REAL_BUILD_DIR "/tmp/sc-gl-real-build")
  endif()
  if(NOT DEFINED SC_GL_REAL_BUILD_TYPE)
    set(SC_GL_REAL_BUILD_TYPE RelWithDebInfo)
  endif()
  set(_src "${SC_GL_REAL_BUILD_DIR}/src")
  file(MAKE_DIRECTORY "${_src}")
  file(WRITE "${_src}/CMakeLists.txt"
    "# gerado por runtime/tools/sc_gl_real_targets.cmake (modo script)\n"
    "cmake_minimum_required(VERSION 3.20)\n"
    "project(sc_gl_real_scratch LANGUAGES C CXX ASM)\n"
    "enable_testing()\n"
    "include(\"${_SC_GLR_TOOLS_DIR}/sc_gl_real_targets.cmake\")\n")
  execute_process(
    COMMAND ${CMAKE_COMMAND} -S "${_src}" -B "${SC_GL_REAL_BUILD_DIR}/build"
            -DCMAKE_BUILD_TYPE=${SC_GL_REAL_BUILD_TYPE} -DCMAKE_OSX_ARCHITECTURES=arm64
    RESULT_VARIABLE _rc)
  if(_rc)
    message(FATAL_ERROR "configure falhou (${_rc})")
  endif()
  execute_process(COMMAND ${CMAKE_COMMAND} --build "${SC_GL_REAL_BUILD_DIR}/build" --target test_gl_real --parallel
                  RESULT_VARIABLE _rc)
  if(_rc)
    message(FATAL_ERROR "build falhou (${_rc})")
  endif()
  execute_process(COMMAND "${SC_GL_REAL_BUILD_DIR}/build/test_gl_real" RESULT_VARIABLE _rc)
  if(_rc)
    message(FATAL_ERROR "test_gl_real falhou (${_rc})")
  endif()
  return()
endif()

if(NOT APPLE)
  message(STATUS "sc_gl_real_targets.cmake: passthrough OpenGL real só no macOS; alvos não criados")
  return()
endif()
if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64")
  message(STATUS "sc_gl_real: build x86_64 — passthrough SDL3/OpenGL omitido (SDL3 Homebrew só arm64)")
  return()
endif()

# ---- defaults (iguais aos de runtime/CMakeLists.txt) --------------------------------------------------
if(NOT DEFINED SC_REPO_ROOT)
  set(SC_REPO_ROOT "${_SC_GLR_REPO_ROOT}")
endif()
if(NOT DEFINED SC_BINARY_PATH)
  set(SC_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub")
endif()
if(NOT DEFINED SC_FIXUPS_PATH)
  set(SC_FIXUPS_PATH "${SC_REPO_ROOT}/out/phase1/fixups.bin")
endif()
set(SC_GLR_CXX_FLAGS -fno-strict-aliasing -fwrapv -ffp-contract=off -Wall -Wextra -Wpedantic -Werror)

# ---- SDL3 ---------------------------------------------------------------------------------------------
if(NOT TARGET sc_glr_sdl3)
  add_library(sc_glr_sdl3 INTERFACE)
  find_package(SDL3 CONFIG QUIET COMPONENTS SDL3-shared)
  if(TARGET SDL3::SDL3)
    target_link_libraries(sc_glr_sdl3 INTERFACE SDL3::SDL3)
    get_target_property(_sdl_inc SDL3::Headers INTERFACE_INCLUDE_DIRECTORIES)
    message(STATUS "sc_gl_real: SDL3 ${SDL3_VERSION} (find_package)")
  else()
    find_package(PkgConfig REQUIRED)
    pkg_check_modules(SC_GLR_SDL3 REQUIRED IMPORTED_TARGET sdl3)
    target_link_libraries(sc_glr_sdl3 INTERFACE PkgConfig::SC_GLR_SDL3)
    set(_sdl_inc ${SC_GLR_SDL3_INCLUDE_DIRS})
    message(STATUS "sc_gl_real: SDL3 ${SC_GLR_SDL3_VERSION} (pkg-config)")
  endif()
  # headers do SDL3 como de sistema (fora do -Wpedantic -Werror)
  if(_sdl_inc)
    target_include_directories(sc_glr_sdl3 SYSTEM INTERFACE ${_sdl_inc})
  endif()
  target_link_libraries(sc_glr_sdl3 INTERFACE "-framework OpenGL" "-framework CoreFoundation")
endif()

# ---- dependências (modo 2: sem os alvos do runtime) ---------------------------------------------------
if(NOT TARGET sc_shims)
  set(CMAKE_CXX_STANDARD 20)
  set(CMAKE_CXX_STANDARD_REQUIRED ON)
  set(CMAKE_CXX_EXTENSIONS OFF)
  set(_R "${_SC_GLR_RUNTIME_DIR}")
  add_library(sc_glr_deps STATIC
    ${_R}/src/sc_loader.cpp ${_R}/src/sc_recomp_support.cpp ${_R}/src/sc_oracle_bridge.S
    ${_R}/src/sc_runtime.cpp ${_R}/src/sc_eh.cpp ${_R}/src/sc_setjmp.cpp ${_R}/src/sc_eh_register.cpp
    ${_R}/src/shims/sc_shims_register.cpp ${_R}/src/shims/sc_shims_det.cpp ${_R}/src/shims/sc_shims_mem_str.cpp
    ${_R}/src/shims/sc_shims_math_fp.cpp ${_R}/src/shims/sc_shims_variadic.cpp ${_R}/src/shims/sc_shims_io_os.cpp
    ${_R}/src/shims/sc_shims_callbacks.cpp ${_R}/src/shims/sc_shims_mach.cpp ${_R}/src/shims/sc_shims_threads.cpp
    ${_R}/src/shims/sc_shims_cxx.cpp ${_R}/src/shims/sc_shims_data.cpp ${_R}/src/shims/sc_shims_gl_noop.cpp
    ${_R}/src/shims/sc_shims_platform.cpp)
  target_include_directories(sc_glr_deps PUBLIC ${_R}/include PRIVATE ${_R}/src ${_R}/src/shims)
  target_compile_options(sc_glr_deps PRIVATE $<$<COMPILE_LANGUAGE:CXX>:${SC_GLR_CXX_FLAGS}>)
  target_link_libraries(sc_glr_deps PUBLIC "-framework CoreFoundation")
  set(_SC_GLR_DEPS sc_glr_deps)
else()
  set(_SC_GLR_DEPS sc_shims sc_runtime sc_loader)
endif()

# ---- sc_shims_gl_real ---------------------------------------------------------------------------------
add_library(sc_shims_gl_real STATIC "${_SC_GLR_RUNTIME_DIR}/src/shims/sc_shims_gl_real.cpp")
target_include_directories(sc_shims_gl_real PUBLIC "${_SC_GLR_RUNTIME_DIR}/include"
                           PRIVATE "${_SC_GLR_RUNTIME_DIR}/src" "${_SC_GLR_RUNTIME_DIR}/src/shims")
target_compile_features(sc_shims_gl_real PUBLIC cxx_std_20)
target_compile_options(sc_shims_gl_real PRIVATE ${SC_GLR_CXX_FLAGS})
target_link_libraries(sc_shims_gl_real PUBLIC ${_SC_GLR_DEPS} sc_glr_sdl3)

# ---- test_gl_real -------------------------------------------------------------------------------------
add_executable(test_gl_real "${_SC_GLR_RUNTIME_DIR}/tests/test_gl_real.cpp")
target_include_directories(test_gl_real PRIVATE "${_SC_GLR_RUNTIME_DIR}/include" "${_SC_GLR_RUNTIME_DIR}/src")
target_compile_features(test_gl_real PRIVATE cxx_std_20)
target_compile_options(test_gl_real PRIVATE -O2 -DSC_TSO=1 ${SC_GLR_CXX_FLAGS})
target_link_libraries(test_gl_real PRIVATE sc_shims_gl_real)
target_compile_definitions(test_gl_real PRIVATE
  SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
  SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}"
  SC_TEST_PHASE0_DIR="${SC_REPO_ROOT}/out/phase0")
if(EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}")
  add_test(NAME test_gl_real COMMAND test_gl_real)
  # precisa de sessão gráfica (WindowServer) e GPU: fora de CI headless, rode pelo label
  set_tests_properties(test_gl_real PROPERTIES LABELS gl_real TIMEOUT 300)
endif()
