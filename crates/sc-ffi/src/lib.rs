//! Unified single Rust `staticlib` for `open-sc` binaries (`sc_headless`, `sc_simcity`).
//!
//! All clean-room Rust crates join here as `rlib` dependencies so Rust `std` is linked
//! exactly once per C++ binary without duplicate-symbol collisions.

pub mod dsp;
pub mod gb;
pub mod hostmem;

// Re-export live RefPack C-ABI symbol from `sc-refpack`.
pub use sc_refpack::ffi::sc_rust_refpack_inflate;

#[cfg(feature = "wgpu")]
mod wgpu_ffi {
    use std::sync::Mutex;

    use sc_gl2wgpu::{Gl2WgpuContext, WgpuStats};

    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ScWgpuStatsC {
        pub draws: u64,
        pub passes: u64,
        pub pipelines_created: u64,
        pub pipeline_hits: u64,
        pub tex_param_skipped: u64,
        pub validation_errors: u64,
    }

    static WGPU_CTX: Mutex<Option<Gl2WgpuContext>> = Mutex::new(None);

    #[unsafe(no_mangle)]
    pub extern "C" fn sc_wgpu_init_headless(width: u32, height: u32) -> bool {
        match Gl2WgpuContext::new_headless(width.max(1), height.max(1)) {
            Ok(ctx) => {
                *WGPU_CTX.lock().unwrap() = Some(ctx);
                true
            }
            Err(_) => false,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn sc_wgpu_shutdown() {
        *WGPU_CTX.lock().unwrap() = None;
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn sc_wgpu_stats() -> ScWgpuStatsC {
        let guard = WGPU_CTX.lock().unwrap();
        let s: WgpuStats = guard.as_ref().map(|c| c.stats).unwrap_or_default();
        ScWgpuStatsC {
            draws: s.draws,
            passes: s.passes,
            pipelines_created: s.pipelines_created,
            pipeline_hits: s.pipeline_hits,
            tex_param_skipped: s.tex_param_skipped,
            validation_errors: s.validation_errors,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ffi_headless_init_and_shutdown_roundtrip() {
            assert!(sc_wgpu_init_headless(64, 64));
            let st = sc_wgpu_stats();
            assert_eq!(st.validation_errors, 0);
            sc_wgpu_shutdown();
        }
    }
}
