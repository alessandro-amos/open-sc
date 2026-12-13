// sc_eh_register.cpp — registra no ScRuntime os shims de exceção C++ guest (D7, sc_eh.cpp) e de
// setjmp/longjmp (D6, sc_setjmp.cpp). Unidade separada: sc_runtime.cpp não depende de sc_eh/sc_setjmp.
#include <string>

#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_runtime.h"
#include "sc_setjmp.h"

bool sc_register_eh_setjmp_shims(ScRuntime &rt, std::string *error) {
    struct Shim {
        const char *name;
        ScFn fn;
    };
    static const Shim kShims[] = {
        {"___cxa_allocate_exception", &sc_shim_cxa_allocate_exception},
        {"___cxa_free_exception", &sc_shim_cxa_free_exception},
        {"___cxa_throw", &sc_shim_cxa_throw},
        {"___cxa_begin_catch", &sc_shim_cxa_begin_catch},
        {"___cxa_end_catch", &sc_shim_cxa_end_catch},
        {"___cxa_rethrow", &sc_shim_cxa_rethrow},
        {"___cxa_call_unexpected", &sc_shim_cxa_call_unexpected},
        {"___cxa_get_exception_ptr", &sc_shim_cxa_get_exception_ptr},
        {"___cxa_current_exception_type", &sc_shim_cxa_current_exception_type},
        {"__Unwind_Resume", &sc_shim_unwind_resume},
        {"_longjmp", &sc_shim_longjmp},
        {"_siglongjmp", &sc_shim_longjmp},
        {"_setjmp", &sc_shim_setjmp},
        {"_sigsetjmp", &sc_shim_setjmp},
    };
    ScLoader *l = rt.loader();
    for (const Shim &s : kShims) {
        bool present = false;
        for (uint32_t id = 0; id < l->import_count() && !present; ++id)
            present = l->import_name(id) == s.name && !l->import_is_data(id);
        if (present && !rt.register_import(s.name, s.fn, error)) return false;
    }
    if (error) error->clear();
    return true;
}
