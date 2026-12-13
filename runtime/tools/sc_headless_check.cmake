# sc_headless_check.cmake — teste de regressão do boot headless (ctest): roda o harness e exige
# código de saída 0 e cada linha esperada (fatos determinísticos) na saída padrão.
#   cmake -DCMD=<bin>|<arg>|… -DEXPECT=<linha1>|<linha2>|… -P sc_headless_check.cmake
# ('|' separa os itens: add_test dividiria os argumentos em ';').
if(NOT CMD OR NOT EXPECT)
  message(FATAL_ERROR "uso: -DCMD=… -DEXPECT=… -P sc_headless_check.cmake")
endif()
string(REPLACE "|" ";" CMD "${CMD}")
string(REPLACE "|" ";" EXPECT "${EXPECT}")
execute_process(COMMAND ${CMD} RESULT_VARIABLE rc OUTPUT_VARIABLE out ERROR_VARIABLE err)
if(NOT rc EQUAL 0)
  message(FATAL_ERROR "código de saída ${rc}\n--- stdout ---\n${out}\n--- stderr ---\n${err}")
endif()
foreach(line IN LISTS EXPECT)
  string(FIND "${out}" "${line}\n" pos)
  if(pos EQUAL -1)
    message(FATAL_ERROR "linha esperada ausente: ${line}\n--- stdout ---\n${out}")
  endif()
endforeach()
list(LENGTH EXPECT n)
message(STATUS "ok: ${n} fatos conferidos")
