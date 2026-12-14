# sc_simcity_targets.cmake — Fase 4 (etapas 4–6/6): o jogo com janela (arm64 nativo).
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
#   sc_manual_ultralight  estático (opcional): src/manual/sc_manual_ultralight.cpp — backend Ultralight 1.4
#                     do EAWebKit cortado (menus/HUD HTML originais). Só entra se o SDK existir em
#                     SC_ULTRALIGHT_SDK (padrão: third_party/ultralight ou out/ultralight_poc/sdk, com
#                     include/Ultralight e bin/libUltralight.dylib); sc_simcity liga as dylibs com rpath e
#                     ganha SC_HAVE_ULTRALIGHT (--no-ultralight desliga em tempo de execução). Sem o SDK
#                     (ou -DSC_WITH_ULTRALIGHT=OFF), tudo segue como antes.
#
#   out/build-arm64/sc_simcity --hidden --silent-audio --max-frames 30 --screenshot out/phase4/boot_frame.ppm
#
# Testes (label phase4; user-data-dir próprio no diretório de build, nunca o de out/phase4):
#   sc_simcity_smoke       5 frames do menu, com --gl-check (glGetError após cada chamada GL): rc 0, 0 erros GL.
#   sc_simcity_flythrough  carrega a cidade de referência e roda 3 s do percurso gravado de câmera:
#                          rc 0, percurso completo, 0 erros GL, eventos de input enviados.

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

# ---- Ultralight 1.4 (opcional; só sc_simcity) ----
option(SC_WITH_ULTRALIGHT "Enable proprietary Ultralight HTML UI backend (SDK proprietário, opcional; padrão OFF)" OFF)
set(SC_ULTRALIGHT_SDK "" CACHE PATH "SDK do Ultralight 1.4 arm64 (include/, bin/, resources/)")
set(_sc_ul_sdk "")
if(SC_WITH_ULTRALIGHT)
  foreach(_c "${SC_ULTRALIGHT_SDK}" "${SC_REPO_ROOT}/third_party/ultralight" "${SC_REPO_ROOT}/out/ultralight_poc/sdk")
    if(_c AND EXISTS "${_c}/include/Ultralight/Ultralight.h" AND EXISTS "${_c}/bin/libUltralight.dylib")
      set(_sc_ul_sdk "${_c}")
      break()
    endif()
  endforeach()
endif()
if(_sc_ul_sdk)
  message(STATUS "sc_simcity: Ultralight SDK em ${_sc_ul_sdk}")
  add_library(sc_manual_ultralight STATIC "${SC_REPO_ROOT}/src/manual/sc_manual_ultralight.cpp")
  target_include_directories(sc_manual_ultralight PUBLIC "${SC_SIMCITY_RUNTIME_DIR}/include" "${SC_REPO_ROOT}/src/manual")
  target_include_directories(sc_manual_ultralight SYSTEM PRIVATE "${_sc_ul_sdk}/include")
  target_compile_options(sc_manual_ultralight PRIVATE ${SC_SIMCITY_COPTS})
  target_link_libraries(sc_manual_ultralight PUBLIC sc_runtime sc_loader
    "${_sc_ul_sdk}/bin/libUltralight.dylib" "${_sc_ul_sdk}/bin/libUltralightCore.dylib"
    "${_sc_ul_sdk}/bin/libWebCore.dylib" "${_sc_ul_sdk}/bin/libAppCore.dylib" z)
else()
  message(STATUS "sc_simcity: Ultralight SDK ausente (ou SC_WITH_ULTRALIGHT=OFF) - UI HTML desligada")
endif()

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
set(SC_RUST_FFI_LIB "${SC_REPO_ROOT}/target/release/libsc_ffi.a")
set(SC_RUST_REFPACK_LIB "${SC_REPO_ROOT}/target/release/libsc_refpack.a")
if(EXISTS "${SC_RUST_FFI_LIB}")
  target_link_libraries(sc_simcity PRIVATE "${SC_RUST_FFI_LIB}")
  set_property(TARGET sc_simcity APPEND PROPERTY LINK_DEPENDS "${SC_RUST_FFI_LIB}")
elseif(EXISTS "${SC_RUST_REFPACK_LIB}")
  target_link_libraries(sc_simcity PRIVATE "${SC_RUST_REFPACK_LIB}")
  set_property(TARGET sc_simcity APPEND PROPERTY LINK_DEPENDS "${SC_RUST_REFPACK_LIB}")
endif()
if(_sc_ul_sdk)
  target_compile_definitions(sc_simcity PRIVATE SC_HAVE_ULTRALIGHT=1 SC_ULTRALIGHT_SDK_DIR="${_sc_ul_sdk}")
  target_link_libraries(sc_simcity PRIVATE sc_manual_ultralight)
  set_target_properties(sc_simcity PROPERTIES BUILD_RPATH "${_sc_ul_sdk}/bin" INSTALL_RPATH "${_sc_ul_sdk}/bin")
endif()

# ---- testes de fumaça (ctest -L phase4) ----
set(_sc_simcity_udd "${CMAKE_CURRENT_BINARY_DIR}/sc_simcity_test_userdata")
add_test(NAME sc_simcity_smoke
  COMMAND ${CMAKE_COMMAND}
    "-DCMD=$<TARGET_FILE:sc_simcity>|--user-data-dir|${_sc_simcity_udd}|--hidden|--silent-audio|--no-ultralight|--max-frames|5|--gl-check"
    "-DEXPECT=simcity\\.main_rc=0[^0-9]|window=1 overlay=1|frames\\.ticks=5 |errors=0 last_error=0x0 |gl_errors_frame_check=0[^0-9]|quit=1 reason=--max-frames"
    -P "${SC_SIMCITY_DIR}/sc_simcity_check.cmake")
set_tests_properties(sc_simcity_smoke PROPERTIES LABELS phase4 TIMEOUT 300 RESOURCE_LOCK sc_simcity_window)
set(_sc_simcity_city "Cities/city_1_1949944732_134646509_4226517216.egb")
if(EXISTS "/Applications/SimCity.app/Contents/Resources/SimCityData/${_sc_simcity_city}")
  add_test(NAME sc_simcity_flythrough
    COMMAND ${CMAKE_COMMAND}
      "-DCMD=$<TARGET_FILE:sc_simcity>|--user-data-dir|${_sc_simcity_udd}|--hidden|--silent-audio|--no-ultralight|--city|${_sc_simcity_city}|--flythrough-seconds|3|--flythrough-settle|1|--flythrough-dir|${CMAKE_CURRENT_BINARY_DIR}/sc_simcity_flythrough|--no-png"
      "-DEXPECT=simcity\\.main_rc=0[^0-9]|flythrough\\.started=1 completed=1 load_timeout=0|flythrough\\.gl_errors=0 |input_events=[1-9]|quit=1 reason=--flythrough-seconds|city\\.requests=1 status=pedido:"
      -P "${SC_SIMCITY_DIR}/sc_simcity_check.cmake")
  set_tests_properties(sc_simcity_flythrough PROPERTIES LABELS phase4 TIMEOUT 600 RESOURCE_LOCK sc_simcity_window)
endif()
if(_sc_ul_sdk)
  # UI HTML ligada: boot até o menu com a página do jogo carregada pelo Ultralight (rc 0, view criada).
  add_test(NAME sc_simcity_ultralight_smoke
    COMMAND ${CMAKE_COMMAND}
      "-DCMD=$<TARGET_FILE:sc_simcity>|--user-data-dir|${_sc_simcity_udd}|--hidden|--silent-audio|--max-frames|90|--ultralight-log-dir|${CMAKE_CURRENT_BINARY_DIR}/sc_simcity_ultralight_logs"
      "-DEXPECT=simcity\\.main_rc=0[^0-9]|ultralight\\.enabled=1 views=[1-9]|quit=1 reason=--max-frames"
      -P "${SC_SIMCITY_DIR}/sc_simcity_check.cmake")
  set_tests_properties(sc_simcity_ultralight_smoke PROPERTIES LABELS phase4 TIMEOUT 300 RESOURCE_LOCK sc_simcity_window)
endif()
