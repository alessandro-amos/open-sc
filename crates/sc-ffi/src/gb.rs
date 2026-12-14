//! C-ABI exports for `crates/sc-glassbox` (Slice 1: `GB::cEcoGameScripts`).

use sc_glassbox::scripts::{self, RegPair};

use crate::hostmem::HostMem;

/// 16-byte dual-register return (`x0:x1` on AAPCS64) matching `(ctx->rax, ctx->rdx)`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScGbRet {
    pub rax: u64,
    pub rdx: u64,
}

impl From<RegPair> for ScGbRet {
    #[inline]
    fn from(p: RegPair) -> Self {
        Self { rax: p.rax, rdx: p.rdx }
    }
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_index_from_id(
    scripts: u64,
    map_off: u32,
    key: u32,
) -> ScGbRet {
    scripts::index_from_id(&HostMem, scripts, map_off as u64, key).into()
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_store_for_rule(scripts: u64, id: i32) -> u64 {
    scripts::store_for_rule(&HostMem, scripts, id)
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_unit_rule_from_index(scripts: u64, id: u32) -> ScGbRet {
    scripts::unit_rule_from_index(&HostMem, scripts, id).into()
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_map_rule_from_index(scripts: u64, id: u32) -> u64 {
    scripts::map_rule_from_index(&HostMem, scripts, id)
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_global_rule_from_index(scripts: u64, id: u32) -> u64 {
    scripts::global_rule_from_index(&HostMem, scripts, id)
}

/// # Safety
/// `scripts` must be a valid host address of a live `GB::cEcoGameScripts` object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_gb_scripts_zone_rule_from_index(scripts: u64, id: u32) -> ScGbRet {
    scripts::zone_rule_from_index(&HostMem, scripts, id).into()
}
