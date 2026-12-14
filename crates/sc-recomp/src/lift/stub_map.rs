//! Mapa stub/slot → import (D3/D4).
//!
//! - `fixups.bin` (binds e lazy binds) dá, para cada slot de `__got`/`__la_symbol_ptr`, o import
//!   que o carregador grava ali (função → slot sintético `synth_offset` na faixa de imports);
//! - cada stub de `__TEXT,__stubs` é `jmp qword ptr [rip+disp]` (FF 25, 6 bytes): o lifter lê o
//!   `disp` e resolve o slot. `call`/`jmp` direto para stub vira `sc_dispatch` no slot sintético
//!   do import; slot só rebaseado (definição local forte, ex. `operator new`, D3) vira chamada
//!   direta da função local; slot sem resolução estática é lido em tempo de execução.

use super::program::{Import, SlotTarget, Stub};
use anyhow::{Context, Result, bail, ensure};
use iced_x86::{Code, Decoder, DecoderOptions};
use std::collections::BTreeMap;

/// Slots com bind para import de função.
pub fn import_slots(binds: &[(u64, u32)], imports: &[Import], image_base: u64) -> BTreeMap<u64, SlotTarget> {
    let mut slots = BTreeMap::new();
    for &(off, id) in binds {
        if imports.get(id as usize).is_some_and(|i| i.synth_offset.is_some()) {
            slots.insert(image_base + off, SlotTarget::Import(id));
        }
    }
    slots
}

/// Decodifica `__stubs` (bytes a partir de `stubs_lo`). `local_slot` resolve slots sem bind.
pub fn decode_stubs(
    stub_bytes: &[u8],
    stubs_lo: u64,
    slots: &BTreeMap<u64, SlotTarget>,
    local_slot: impl Fn(u64) -> Option<SlotTarget>,
) -> Result<BTreeMap<u64, Stub>> {
    let mut stubs = BTreeMap::new();
    let mut off = 0usize;
    while off < stub_bytes.len() {
        let a = stubs_lo + off as u64;
        let mut d = Decoder::with_ip(64, &stub_bytes[off..], a, DecoderOptions::NONE);
        let ins = d.decode();
        if ins.is_invalid() || ins.code() != Code::Jmp_rm64 || !ins.is_ip_rel_memory_operand() {
            bail!("__stubs: {a:#x} não é jmp [rip+disp]");
        }
        let slot = ins.ip_rel_memory_address();
        let target = slots.get(&slot).copied().or_else(|| local_slot(slot));
        stubs.insert(a, Stub { addr: a, slot, target });
        off += ins.len();
    }
    Ok(stubs)
}

/// Entradas de uma tabela de `fixups.bin`: (primeiro `u64`, índice).
pub fn read_fixup_table(fx: &[u8], table: usize, entry_size: usize) -> Result<Vec<(u64, usize)>> {
    let u32_at = |o: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(fx.get(o..o + 4).context("fixups.bin truncado")?.try_into()?))
    };
    let u64_at = |o: usize| -> Result<u64> {
        Ok(u64::from_le_bytes(fx.get(o..o + 8).context("fixups.bin truncado")?.try_into()?))
    };
    ensure!(fx.len() >= 240 && &fx[0..8] == b"SCFX0001", "fixups.bin: magic inválido");
    let d = 96 + 16 * table;
    let (toff, count, esz) = (u64_at(d)? as usize, u32_at(d + 8)? as usize, u32_at(d + 12)? as usize);
    ensure!(esz == entry_size, "fixups.bin: tabela {table} com entrada de {esz} bytes (esperado {entry_size})");
    (0..count).map(|i| Ok((u64_at(toff + i * esz)?, i))).collect()
}

/// Lê as tabelas BINDS e LAZY_BINDS de `fixups.bin` (layout em `runtime/include/sc_fixups_format.h`):
/// devolve (offset de imagem do slot, import_id).
pub fn read_fixup_binds(fx: &[u8], image_base: u64) -> Result<Vec<(u64, u32)>> {
    let u32_at = |o: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(fx.get(o..o + 4).context("fixups.bin truncado")?.try_into()?))
    };
    let u64_at = |o: usize| -> Result<u64> {
        Ok(u64::from_le_bytes(fx.get(o..o + 8).context("fixups.bin truncado")?.try_into()?))
    };
    ensure!(fx.len() >= 240 && &fx[0..8] == b"SCFX0001", "fixups.bin: magic inválido");
    ensure!(u32_at(8)? == 1, "fixups.bin: versão não suportada");
    ensure!(u64_at(32)? == image_base, "fixups.bin: image_base difere de symbols.sqlite");
    let mut out = Vec::new();
    for table in [2usize, 3] {
        let d = 96 + 16 * table;
        let (toff, count, esz) = (u64_at(d)? as usize, u32_at(d + 8)? as usize, u32_at(d + 12)? as usize);
        ensure!(esz == 24, "fixups.bin: entrada de bind com {esz} bytes");
        for i in 0..count {
            let e = toff + i * esz;
            out.push((u64_at(e)?, u32_at(e + 8)?));
        }
    }
    out.sort();
    Ok(out)
}
