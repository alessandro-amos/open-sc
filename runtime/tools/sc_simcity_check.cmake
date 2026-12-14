# sc_simcity_check.cmake — testes de fumaça do sc_simcity (ctest, label phase4): roda o jogo com janela
# oculta e exige código de saída 0 e cada regex esperada na saída padrão (relatório simcity.* / gl.* /
# flythrough.*).
#   cmake -DCMD=<bin>|<arg>|… -DEXPECT=<regex1>|<regex2>|… -P sc_simcity_check.cmake
# ('|' separa os itens: add_test dividiria os argumentos em ';').
if(NOT CMD OR NOT EXPECT)
  message(FATAL_ERROR "uso: -DCMD=… -DEXPECT=… -P sc_simcity_check.cmake")
endif()
string(REPLACE "|" ";" CMD "${CMD}")
string(REPLACE "|" ";" EXPECT "${EXPECT}")
execute_process(COMMAND ${CMD} RESULT_VARIABLE rc OUTPUT_VARIABLE out ERROR_VARIABLE err)
if(NOT rc EQUAL 0)
  message(FATAL_ERROR "código de saída ${rc}\n--- stdout ---\n${out}\n--- stderr ---\n${err}")
endif()
foreach(re IN LISTS EXPECT)
  if(NOT out MATCHES "${re}")
    message(FATAL_ERROR "regex esperada ausente: ${re}\n--- stdout ---\n${out}\n--- stderr (fim) ---\n${err}")
  endif()
endforeach()
list(LENGTH EXPECT n)
message(STATUS "ok: ${n} fatos conferidos")
