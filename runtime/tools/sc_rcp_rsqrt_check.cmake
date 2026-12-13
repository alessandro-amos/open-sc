# Determinismo da tabela analítica de rcp*/rsqrt* (D2): `sc_rcp_rsqrt_measure --analytic` regenera
# exatamente o sc_rcp_rsqrt_lut_data.h versionado (só enquanto ele ainda é o placeholder analítico).
execute_process(COMMAND ${TOOL} --analytic --out ${OUT} RESULT_VARIABLE rc)
if(NOT rc EQUAL 0)
  message(FATAL_ERROR "sc_rcp_rsqrt_measure --analytic falhou (${rc})")
endif()
execute_process(COMMAND ${CMAKE_COMMAND} -E compare_files ${OUT} ${EXPECTED} RESULT_VARIABLE diff)
if(NOT diff EQUAL 0)
  message(FATAL_ERROR "${EXPECTED} difere da tabela analítica regenerada (${OUT})")
endif()
