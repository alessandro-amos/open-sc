//! Slice 1: `GB::cEcoGameScripts` clean-room read-only lookups (13 leaf integer functions,
//! ~8.6% of GlassBox simulation self CPU).
//!
//! Bit-exact reproduction of:
//! - `IndexFrom{Resource,Map,UnitEntry,ZoneEntry,PathEntry,PointEntry,PathFilter,SinkEntry}ID`
//! - `UnitRuleFromIndex`, `MapRuleFromIndex`, `GlobalRuleFromIndex`, `ZoneRuleFromIndex`
//! - `StoreForRule`

#![forbid(unsafe_code)]

use crate::mem::GuestMem;

/// Known `vector_map<u32, i32>` field offsets inside `GB::cEcoGameScripts`.
pub mod map_offsets {
    pub const RULE_SET_BEGIN: u64 = 0x0b8;
    pub const RESOURCE_ID: u64 = 0x118;
    pub const MAP_ID: u64 = 0x228;
    pub const UNIT_ENTRY_ID: u64 = 0x2a0;
    pub const ZONE_ENTRY_ID: u64 = 0x318;
    pub const SINK_ENTRY_ID: u64 = 0x390;
    pub const PATH_ENTRY_ID: u64 = 0x4a0;
    pub const POINT_ENTRY_ID: u64 = 0x518;
    pub const PATH_FILTER_ID: u64 = 0x590;
}

/// Dual-register return `(rax, rdx)` preserving exact SysV register outputs for shadow/diff checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegPair {
    pub rax: u64,
    pub rdx: u64,
}

/// Binary search over a sorted `eastl::vector_map<u32, i32>` at `scripts + map_off`.
/// Each entry is 8 bytes: `(key: u32 @ +0, value: i32 @ +4)`.
///
/// Returns `rax = value as u32 as u64` (zero-extended) when found, or `0x0000_0000_FFFF_FFFF`
/// when absent, with `rdx = upper_bound_ptr` matching the original binary.
#[inline]
pub fn index_from_id<M: GuestMem>(mem: &M, scripts: u64, map_off: u64, key: u32) -> RegPair {
    let mut first = mem.ld64(scripts.wrapping_add(map_off));
    let end = mem.ld64(scripts.wrapping_add(map_off).wrapping_add(8));
    let diff = end.wrapping_sub(first) as i64;
    if diff > 0 {
        let mut len = (diff as u64) >> 3;
        loop {
            let half = len >> 1;
            let mid = first.wrapping_add(half.wrapping_mul(8));
            if mem.ld32(mid) < key {
                first = mid.wrapping_add(8);
                len = len.wrapping_sub(half).wrapping_sub(1);
            } else {
                len = half;
            }
            if (len as i64) <= 0 {
                break;
            }
        }
    }
    let hi = if first != end && mem.ld32(first) <= key {
        first.wrapping_add(8)
    } else {
        first
    };
    let rax = if first == hi {
        0xFFFF_FFFFu64
    } else {
        mem.ld32(first.wrapping_add(4)) as u64
    };
    RegPair { rax, rdx: hi }
}

/// `GB::cEcoGameScripts::StoreForRule(int id)` (`0x10043ed40`).
/// If `id < 0`, indexes rule-set 0; otherwise indexes `(id as u32) >> 20`.
/// Returns `rule_set + 8` if non-null, else `0`.
#[inline]
pub fn store_for_rule<M: GuestMem>(mem: &M, scripts: u64, id: i32) -> u64 {
    let rs_begin = mem.ld64(scripts.wrapping_add(map_offsets::RULE_SET_BEGIN));
    let slot_addr = if id < 0 {
        rs_begin
    } else {
        let set_idx = ((id as u32) >> 20) as u64;
        rs_begin.wrapping_add(set_idx.wrapping_mul(8))
    };
    let rule_set = mem.ld64(slot_addr);
    if rule_set == 0 {
        0
    } else {
        rule_set.wrapping_add(8)
    }
}

/// `GB::cEcoGameScripts::UnitRuleFromIndex(int id)` (`0x10043fa70`).
/// Indexes `eastl::deque<cEcoUnitRule, 4>` (`sizeof(cEcoUnitRule) == 0xB8`).
#[inline]
pub fn unit_rule_from_index<M: GuestMem>(mem: &M, scripts: u64, id: u32) -> RegPair {
    let set_idx = (id >> 20) as u64;
    let local = (id & 0xF_FFFF) as u64;
    let rs_begin = mem.ld64(scripts.wrapping_add(map_offsets::RULE_SET_BEGIN));
    let rule_set = mem.ld64(rs_begin.wrapping_add(set_idx.wrapping_mul(8)));

    let cur = mem.ld64(rule_set.wrapping_add(0x40));
    let begin = mem.ld64(rule_set.wrapping_add(0x48));
    // Exact signed division by 0xB8 (8 * 23): arithmetic shift right 3, then mul inverse of 23 mod 2^64.
    let diff_words = (cur.wrapping_sub(begin) as i64 >> 3) as u64;
    let off = diff_words.wrapping_mul(0xd37a_6f4d_e9bd_37a7).wrapping_add(local);

    if off <= 3 {
        let ptr = cur.wrapping_add(local.wrapping_mul(0xB8));
        RegPair {
            rax: ptr,
            rdx: rule_set,
        }
    } else {
        let node = mem.ld64(rule_set.wrapping_add(0x58));
        let t = off.wrapping_add(0x100_0000);
        let adj = if (t as i64) >= 0 {
            t
        } else {
            off.wrapping_add(0x100_0003)
        };
        let q = ((adj as i64) >> 2) as u64;
        let rem = off.wrapping_sub(q.wrapping_mul(4).wrapping_add(0xffff_ffff_ff00_0000));
        let chunk_ptr = mem.ld64(node.wrapping_add(q.wrapping_mul(8)).wrapping_add(0xffff_ffff_fe00_0000));
        let ptr = chunk_ptr.wrapping_add(rem.wrapping_mul(0xB8));
        RegPair { rax: ptr, rdx: node }
    }
}

/// `GB::cEcoGameScripts::MapRuleFromIndex(int id)` (`0x10043fb00`).
#[inline]
pub fn map_rule_from_index<M: GuestMem>(mem: &M, scripts: u64, id: u32) -> u64 {
    let set_idx = (id >> 20) as u64;
    let local = (id & 0xF_FFFF) as u64;
    let rs_begin = mem.ld64(scripts.wrapping_add(map_offsets::RULE_SET_BEGIN));
    let rule_set = mem.ld64(rs_begin.wrapping_add(set_idx.wrapping_mul(8)));
    mem.ld64(rule_set.wrapping_add(0x88)).wrapping_add(local.wrapping_mul(0x50))
}

/// `GB::cEcoGameScripts::GlobalRuleFromIndex(int id)` (`0x10043fb30`).
#[inline]
pub fn global_rule_from_index<M: GuestMem>(mem: &M, scripts: u64, id: u32) -> u64 {
    let set_idx = (id >> 20) as u64;
    let local = (id & 0xF_FFFF) as u64;
    let rs_begin = mem.ld64(scripts.wrapping_add(map_offsets::RULE_SET_BEGIN));
    let rule_set = mem.ld64(rs_begin.wrapping_add(set_idx.wrapping_mul(8)));
    mem.ld64(rule_set.wrapping_add(0xa8)).wrapping_add(local.wrapping_mul(0x70))
}

/// `GB::cEcoGameScripts::ZoneRuleFromIndex(int id)` (`0x10043fb60`).
#[inline]
pub fn zone_rule_from_index<M: GuestMem>(mem: &M, scripts: u64, id: u32) -> RegPair {
    let set_idx = (id >> 20) as u64;
    let local = (id & 0xF_FFFF) as u64;
    let rs_begin = mem.ld64(scripts.wrapping_add(map_offsets::RULE_SET_BEGIN));
    let rule_set = mem.ld64(rs_begin.wrapping_add(set_idx.wrapping_mul(8)));
    let rax = mem.ld64(rule_set.wrapping_add(0xc8)).wrapping_add(local << 8);
    RegPair { rax, rdx: rs_begin }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::SliceMem;

    #[test]
    fn index_from_id_handles_empty_single_sorted_and_missing_keys() {
        let base = 0x1000_0000u64;
        let mut mem = SliceMem::new(base, 0x2000);
        let scripts = base;
        let arr = base + 0x1000;

        // Empty map
        mem.write_u64(scripts + map_offsets::RESOURCE_ID, arr);
        mem.write_u64(scripts + map_offsets::RESOURCE_ID + 8, arr);
        assert_eq!(
            index_from_id(&mem, scripts, map_offsets::RESOURCE_ID, 42),
            RegPair {
                rax: 0xFFFF_FFFF,
                rdx: arr
            }
        );

        // Populated sorted map: [(0, 10), (100, 20), (0xFFFF_FFFF, 30)]
        let pairs = [(0u32, 10u32), (100, 20), (0xFFFF_FFFF, 30)];
        for (i, &(k, v)) in pairs.iter().enumerate() {
            mem.write_u32(arr + (i as u64) * 8, k);
            mem.write_u32(arr + (i as u64) * 8 + 4, v);
        }
        mem.write_u64(scripts + map_offsets::RESOURCE_ID + 8, arr + 24);

        assert_eq!(index_from_id(&mem, scripts, map_offsets::RESOURCE_ID, 0).rax, 10);
        assert_eq!(index_from_id(&mem, scripts, map_offsets::RESOURCE_ID, 100).rax, 20);
        assert_eq!(index_from_id(&mem, scripts, map_offsets::RESOURCE_ID, 0xFFFF_FFFF).rax, 30);
        assert_eq!(index_from_id(&mem, scripts, map_offsets::RESOURCE_ID, 50).rax, 0xFFFF_FFFF);
    }

    #[test]
    fn rule_from_index_and_store_for_rule_cover_inline_and_deque_node_paths() {
        let base = 0x2000_0000u64;
        let mut mem = SliceMem::new(base, 0x4000);
        let scripts = base;
        let rs_arr = base + 0x1000;
        let rs0 = base + 0x1100;
        let rs1 = base + 0x1200;
        let chunk0 = base + 0x2000;
        let chunk1 = base + 0x2800;
        let node_arr = base + 0x3000;

        mem.write_u64(scripts + map_offsets::RULE_SET_BEGIN, rs_arr);
        mem.write_u64(rs_arr, rs0);
        mem.write_u64(rs_arr + 8, rs1);

        // StoreForRule: negative id -> rs0 + 8; positive id in set 1 -> rs1 + 8
        assert_eq!(store_for_rule(&mem, scripts, -1), rs0 + 8);
        assert_eq!(store_for_rule(&mem, scripts, 1 << 20), rs1 + 8);

        // Deque with mpBegin == chunk0, mpCurrent == chunk0 + 0xB8 (index 1 inside chunk0)
        mem.write_u64(rs0 + 0x40, chunk0 + 0xB8);
        mem.write_u64(rs0 + 0x48, chunk0);
        mem.write_u64(rs0 + 0x58, node_arr);
        mem.write_u64(node_arr, chunk0);
        mem.write_u64(node_arr + 8, chunk1);

        // Local 2 => off = 1 + 2 = 3 (<= 3, fast inline path)
        let r_fast = unit_rule_from_index(&mem, scripts, 2);
        assert_eq!(r_fast, RegPair { rax: chunk0 + 3 * 0xB8, rdx: rs0 });

        // Local 4 => off = 1 + 4 = 5 (> 3, node_arr[1] + 1*0xB8)
        let r_node = unit_rule_from_index(&mem, scripts, 4);
        assert_eq!(r_node, RegPair { rax: chunk1 + 0xB8, rdx: node_arr });

        // Map / Global / Zone rules
        mem.write_u64(rs1 + 0x88, base + 0x3200);
        mem.write_u64(rs1 + 0xa8, base + 0x3400);
        mem.write_u64(rs1 + 0xc8, base + 0x3600);
        let id = (1u32 << 20) | 3;
        assert_eq!(map_rule_from_index(&mem, scripts, id), base + 0x3200 + 3 * 0x50);
        assert_eq!(global_rule_from_index(&mem, scripts, id), base + 0x3400 + 3 * 0x70);
        assert_eq!(
            zone_rule_from_index(&mem, scripts, id),
            RegPair { rax: base + 0x3600 + (3 << 8), rdx: rs_arr }
        );
    }
}
