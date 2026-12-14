# sc_simcity_targets.cmake — Fase 4 (etapa 4/6): o jogo com janela (arm64 nativo).
#
# Incluir no fim de runtime/CMakeLists.txt, depois de sc_headless/sc_gl_real/sc_audio_sdl3/sc_ui_overlay:
#
#   include(tools/sc_simcity_targets.cmake)
#
# Alvos (só arm64, SDL3 do Homebrew):
#   sc_manual_window  estático: src/manual/{sc_manual_d8,sc_manual_sdl3}.cpp com SC_HAVE_SDL3 (Canvas
#                     real: janela SDL3 + GL 3.2 Core + overlay ImGui). Substitui sc_manual no link.
#   sc_simcity        executável: libsc_recomp_game.a + sc_manual_window + shims (headless, GL real,
#                     áudio SDL3) → _main da imagem.
#
#   out/build-arm64/sc_simcity --hidden --silent-audio --max-frames 30 --screenshot out/phase4/boot_frame.ppm

if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64" OR
   (NOT CMAKE_OSX_ARCHITECTURES AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64"))
  message(STATUS "sc_simcity: build x86_64 - omitido (janela/GL real/áudio só em arm64)")
  return()
endif()
foreach(_t sc_shims_gl_real sc_audio_sdl3 sc_ui_overlay sc_manual sc_shims sc_runtime sc_loader)
  if(NOT TARGET ${_t})
    message(STATUS "sc_simcity: alvo ${_t} ausente - sc_simcity não criado")
    return()
  endif()
endforeach()

set(SC_SIMCITY_DIR "${CMAKE_CURRENT_LIST_DIR}")
get_filename_component(SC_SIMCITY_RUNTIME_DIR "${SC_SIMCITY_DIR}/.." ABSOLUTE)
if(NOT DEFINED SC_REPO_ROOT)
  get_filename_component(SC_REPO_ROOT "${SC_SIMCITY_RUNTIME_DIR}/.." ABSOLUTE)
endif()
set(SC_SIMCITY_COPTS -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -Wall -Wextra -Wpedantic -Werror)

# ---- overrides `manual` com janela real ----
add_library(sc_manual_window STATIC
  "${SC_REPO_ROOT}/src/manual/sc_manual_d8.cpp"
  "${SC_REPO_ROOT}/src/manual/sc_manual_sdl3.cpp")
target_include_directories(sc_manual_window PUBLIC "${SC_SIMCITY_RUNTIME_DIR}/include" "${SC_REPO_ROOT}/src/manual")
target_compile_definitions(sc_manual_window PRIVATE SC_HAVE_SDL3=1)
target_compile_options(sc_manual_window PRIVATE ${SC_SIMCITY_COPTS})
target_link_libraries(sc_manual_window PUBLIC sc_runtime sc_shims_gl_real sc_ui_overlay)

# ---- executável ----
if(NOT DEFINED SC_RECOMP_GAME_LIB)
  set(SC_RECOMP_GAME_LIB "${SC_REPO_ROOT}/out/phase3/recomp-build/libsc_recomp_game.a")
endif()
if(TARGET sc_recomp_game)
  set(_sc_simcity_game sc_recomp_game)
elseif(EXISTS "${SC_RECOMP_GAME_LIB}")
  set(_sc_simcity_game "${SC_RECOMP_GAME_LIB}")
else()
  message(STATUS "sc_simcity: ${SC_RECOMP_GAME_LIB} ausente - alvo não criado")
  return()
endif()

add_executable(sc_simcity "${SC_SIMCITY_DIR}/sc_simcity.cpp")
target_include_directories(sc_simcity PRIVATE
  "${SC_SIMCITY_RUNTIME_DIR}/include" "${SC_SIMCITY_RUNTIME_DIR}/src" "${SC_SIMCITY_RUNTIME_DIR}/src/shims"
  "${SC_REPO_ROOT}/src/manual")
target_compile_definitions(sc_simcity PRIVATE SC_SIMCITY_REPO_ROOT="${SC_REPO_ROOT}")
target_compile_options(sc_simcity PRIVATE ${SC_SIMCITY_COPTS})
# ld64 revarre os estáticos: as dependências cíclicas (código levantado ↔ manual ↔ runtime) fecham.
# sc_manual_window (e NÃO sc_manual) fornece os sc_fn_* manual.
target_link_libraries(sc_simcity PRIVATE ${_sc_simcity_game} sc_manual_window sc_audio_sdl3 sc_shims_gl_real sc_ui_overlay
                      sc_shims sc_runtime sc_loader "-framework CoreFoundation")
set_property(TARGET sc_simcity APPEND PROPERTY LINK_DEPENDS "${SC_RECOMP_GAME_LIB}")
