/*
 * sc_lift_rt.h — header único do código levantado pelo lifter da Fase 2.
 *
 * sc_recomp.h continua sendo a interface enxuta do esqueleto da Fase 1 (tabelas g_sc_*,
 * sc_unimplemented_fn) e não muda; os .cpp traduzidos incluem este arquivo, que o puxa junto
 * com os helpers de memória (D5), FP/MXCSR (D2), flags (D2), dispatch/pilha (D4/D6) e os
 * helpers de instrução do lifter (sc_lift_ops.h: lanes de XMM, div/mul largos, sc_img), exceções
 * C++ guest (sc_eh.h, D7) e setjmp/longjmp intrínsecos (sc_setjmp.h, D6).
 *
 * Compilar sempre com: -std=c++20 -fno-strict-aliasing -fwrapv -ffp-contract=off
 * (nunca -ffast-math) e, por unidade, -DSC_TSO=0|1 (padrão 1) ou -DSC_MEM_PLAIN=1 (TSan).
 */
#ifndef SC_LIFT_RT_H
#define SC_LIFT_RT_H

#include "sc_recomp.h"
#include "sc_mem.h"
#include "sc_fp.h"
#include "sc_flags.h"
#include "sc_runtime.h"
#include "sc_lift_ops.h"
#include "sc_eh.h"
#include "sc_setjmp.h"

#endif /* SC_LIFT_RT_H */
