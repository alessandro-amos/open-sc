//! Exceções C++ (D7): LSDA de cada função lida de `__unwind_info` + `__gcc_except_tab`, com a
//! mesma lógica validada de `sc-analyze` (`eh.rs`), mais a action table e a type table
//! **resolvidas** para o que o código gerado precisa em cada call site.
//!
//! Formato real em `SimCitysub` (conferido em [`EhStats`] pelo teste/auditoria):
//! - 7.958 LSDAs, todas pelo índice de `__unwind_info` (nenhuma FDE de `__eh_frame` traz LSDA);
//! - `lpstart_enc = 0xff` (landing pads relativos ao início da função), call-site table em
//!   ULEB128 (`cs_enc = 0x01`);
//! - `ttype_enc = 0xff` (sem type table: só cleanups) ou `0x9b` = `DW_EH_PE_indirect |
//!   DW_EH_PE_pcrel | DW_EH_PE_sdata4`: cada entrada (4 B, indexada para trás a partir de
//!   `ttype_base`) é um deslocamento PC-relativo para um slot do `__got` que, por rebase, aponta
//!   para o `std::type_info`; deslocamento 0 = entrada nula (`catch (...)`);
//! - filtros negativos (especificação de exceção): lista ULEB128 de índices da type table
//!   terminada por 0, em `ttype_base + (-filtro - 1)`; no binário só aparece a lista vazia
//!   (`throw()`).
//!
//! Slot do `__got` com bind (type_info importado) não ocorre e vira erro de carga: o tipo só
//! seria conhecido depois do carregador, e a comparação por offset de imagem deixaria de valer.

use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// Uma entrada da call-site table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallSite {
    pub start: u64,
    pub end: u64,
    /// 0 = sem landing pad (a exceção continua desenrolando).
    pub landing_pad: u64,
    /// 0 = cleanup puro; senão 1 + offset do primeiro registro na action table.
    pub action: u64,
}

/// Um registro de uma cadeia da action table, já resolvido contra a type table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EhFilter {
    /// `tfilter > 0`: `catch (T)`; `type_info` = endereço guest do `std::type_info` (0 =
    /// `catch (...)`).
    Catch { filter: i64, type_info: u64 },
    /// `tfilter == 0`: cleanup no meio da cadeia.
    Cleanup,
    /// `tfilter < 0`: especificação de exceção (`throw(T...)`); `types` vazio = `throw()`.
    Spec { filter: i64, types: Vec<u64> },
}

/// LSDA decodificada de uma função.
#[derive(Clone, Debug, Default)]
pub struct FuncEh {
    pub func: u64,
    pub lsda: u64,
    pub lpstart_enc: u8,
    pub cs_enc: u8,
    pub ttype_enc: u8,
    /// Fim da type table (entradas indexadas para trás), se houver.
    pub ttype_base: Option<u64>,
    pub call_sites: Vec<CallSite>,
    /// `action` do call site (1 + offset) → cadeia resolvida.
    pub chains: BTreeMap<u64, Vec<EhFilter>>,
}

impl FuncEh {
    /// Call site que cobre a instrução `call` em `[addr, next_ip)`: o unwinder procura
    /// `next_ip - 1` (endereço de retorno − 1) na tabela.
    pub fn call_site_for(&self, next_ip: u64) -> Option<&CallSite> {
        let ip = next_ip.wrapping_sub(1);
        self.call_sites.iter().find(|c| c.start <= ip && ip < c.end)
    }
    pub fn landing_pads(&self) -> BTreeSet<u64> {
        self.call_sites.iter().filter(|c| c.landing_pad != 0).map(|c| c.landing_pad).collect()
    }
}

/// Contagens para a auditoria (D7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EhStats {
    pub functions: usize,
    pub call_sites: usize,
    pub landing_pads: usize,
    /// (lpstart_enc, ttype_enc, cs_enc) → nº de LSDAs.
    pub encodings: BTreeMap<(u8, u8, u8), usize>,
    /// Registros de action por tipo de filtro (positivo, zero, negativo).
    pub filters_pos: usize,
    pub filters_zero: usize,
    pub filters_neg: usize,
    /// type_info referenciado (0 = catch(...)) → nº de registros de action que o citam.
    pub type_infos: BTreeMap<u64, usize>,
    /// Especificações de exceção encontradas (lista de type_info) → nº de registros.
    pub specs: BTreeMap<Vec<u64>, usize>,
    /// Call sites com action == 0 e landing pad (cleanup puro).
    pub cleanup_only_sites: usize,
}

struct Reader<'a> {
    vm: &'a dyn Fn(u64, usize) -> Option<&'a [u8]>,
}

impl<'a> Reader<'a> {
    fn bytes(&self, a: u64, n: usize) -> Result<&'a [u8]> {
        (self.vm)(a, n).with_context(|| format!("LSDA: {n} bytes em {a:#x} fora da imagem"))
    }
    fn u8(&self, a: u64) -> Result<u8> {
        Ok(self.bytes(a, 1)?[0])
    }
    fn uleb(&self, a: u64) -> Result<(u64, u64)> {
        let (mut v, mut s, mut n) = (0u64, 0u32, 0u64);
        loop {
            let b = self.u8(a + n)?;
            n += 1;
            ensure!(s < 64, "ULEB128 longo demais em {a:#x}");
            v |= u64::from(b & 0x7f) << s;
            s += 7;
            if b & 0x80 == 0 {
                return Ok((v, n));
            }
        }
    }
    fn sleb(&self, a: u64) -> Result<(i64, u64)> {
        let (mut v, mut s, mut n) = (0i64, 0u32, 0u64);
        loop {
            let b = self.u8(a + n)?;
            n += 1;
            ensure!(s < 64, "SLEB128 longo demais em {a:#x}");
            v |= i64::from(b & 0x7f) << s;
            s += 7;
            if b & 0x80 == 0 {
                if s < 64 && b & 0x40 != 0 {
                    v |= -1i64 << s;
                }
                return Ok((v, n));
            }
        }
    }
    /// Ponteiro DWARF (`DW_EH_PE_*`) em `at`: (valor, bytes lidos). Com o bit 0x80 (indireto),
    /// devolve o endereço do slot (quem chama desreferencia).
    fn ptr(&self, at: u64, enc: u8) -> Result<(u64, u64)> {
        ensure!(enc != 0xff, "ponteiro DWARF omitido em {at:#x}");
        let (v, n): (u64, u64) = match enc & 0x0f {
            0x00 | 0x04 | 0x0c => (u64::from_le_bytes(self.bytes(at, 8)?.try_into()?), 8),
            0x01 => self.uleb(at)?,
            0x09 => {
                let (v, n) = self.sleb(at)?;
                (v as u64, n)
            }
            0x02 => (u64::from(u16::from_le_bytes(self.bytes(at, 2)?.try_into()?)), 2),
            0x0a => (i16::from_le_bytes(self.bytes(at, 2)?.try_into()?) as i64 as u64, 2),
            0x03 => (u64::from(u32::from_le_bytes(self.bytes(at, 4)?.try_into()?)), 4),
            0x0b => (i32::from_le_bytes(self.bytes(at, 4)?.try_into()?) as i64 as u64, 4),
            e => bail!("codificação de ponteiro DWARF {e:#x} não suportada em {at:#x}"),
        };
        let v = match enc & 0x70 {
            0x00 => v,
            0x10 => at.wrapping_add(v),
            e => bail!("aplicação de ponteiro DWARF {e:#x} não suportada em {at:#x}"),
        };
        Ok((v, n))
    }
}

/// Tamanho de uma entrada da type table para `ttype_enc`.
fn ttype_size(enc: u8) -> Result<u64> {
    Ok(match enc & 0x0f {
        0x00 | 0x04 | 0x0c => 8,
        0x02 | 0x0a => 2,
        0x03 | 0x0b => 4,
        e => bail!("type table com codificação de tamanho variável {e:#x}"),
    })
}

/// Índice de LSDA de `__unwind_info` (bytes da seção): início da função → LSDA.
pub fn unwind_info_lsdas(ui: &[u8], image_base: u64) -> Result<BTreeMap<u64, u64>> {
    let u32at = |o: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(ui.get(o..o + 4).context("__unwind_info truncado")?.try_into()?))
    };
    ensure!(u32at(0)? == 1, "__unwind_info versão {} (esperado 1)", u32at(0)?);
    let index_off = u32at(20)? as usize;
    let index_count = u32at(24)? as usize;
    let mut out = BTreeMap::new();
    for i in 0..index_count.saturating_sub(1) {
        let e = index_off + i * 12;
        let lsda_start = u32at(e + 8)? as usize;
        let lsda_end = u32at(e + 12 + 8)? as usize;
        let mut o = lsda_start;
        while o < lsda_end {
            out.insert(image_base + u64::from(u32at(o)?), image_base + u64::from(u32at(o + 4)?));
            o += 8;
        }
    }
    Ok(out)
}

/// Decodifica a LSDA em `at` da função `func`. `deref_slot(slot)` lê o ponteiro (guest, sem
/// slide) gravado num slot de type table indireta; erro se o slot tiver bind.
pub fn parse_lsda<'a>(
    vm: &'a dyn Fn(u64, usize) -> Option<&'a [u8]>,
    func: u64,
    at: u64,
    deref_slot: &dyn Fn(u64) -> Result<u64>,
) -> Result<FuncEh> {
    let r = Reader { vm };
    let mut p = at;
    let lpstart_enc = r.u8(p)?;
    p += 1;
    let mut lpstart = func;
    if lpstart_enc != 0xff {
        let (v, n) = r.ptr(p, lpstart_enc)?;
        lpstart = v;
        p += n;
    }
    let ttype_enc = r.u8(p)?;
    p += 1;
    let mut ttype_base = None;
    if ttype_enc != 0xff {
        let (off, n) = r.uleb(p)?;
        p += n;
        ttype_base = Some(p + off);
    }
    let cs_enc = r.u8(p)?;
    p += 1;
    let (cs_len, n) = r.uleb(p)?;
    p += n;
    let cs_end = p + cs_len;
    let mut call_sites = vec![];
    while p < cs_end {
        let (s, n) = r.ptr(p, cs_enc & 0x0f)?;
        p += n;
        let (l, n) = r.ptr(p, cs_enc & 0x0f)?;
        p += n;
        let (lp, n) = r.ptr(p, cs_enc & 0x0f)?;
        p += n;
        let (act, n) = r.uleb(p)?;
        p += n;
        call_sites.push(CallSite {
            start: func + s,
            end: func + s + l,
            landing_pad: if lp == 0 { 0 } else { lpstart + lp },
            action: act,
        });
    }
    ensure!(p == cs_end, "LSDA {at:#x}: call-site table passa do fim declarado");
    let action_table = cs_end;

    // type table: entrada i (1-based) → endereço guest do type_info (0 = catch(...))
    let type_entry = |i: u64| -> Result<u64> {
        let Some(base) = ttype_base else { bail!("LSDA {at:#x}: filtro {i} sem type table") };
        let sz = ttype_size(ttype_enc)?;
        let ea = base - i * sz;
        // valor cru 0 = entrada nula, independente da aplicação (pcrel não se aplica ao nulo)
        let raw = r.bytes(ea, sz as usize)?;
        if raw.iter().all(|&b| b == 0) {
            return Ok(0);
        }
        let (v, _) = r.ptr(ea, ttype_enc & 0x7f)?;
        if ttype_enc & 0x80 != 0 { deref_slot(v) } else { Ok(v) }
    };

    let mut chains = BTreeMap::new();
    for cs in &call_sites {
        if cs.action == 0 || chains.contains_key(&cs.action) {
            continue;
        }
        let mut chain = Vec::new();
        let mut q = action_table + cs.action - 1;
        let mut guard = 0;
        loop {
            guard += 1;
            ensure!(guard < 4096, "LSDA {at:#x}: cadeia de action cíclica");
            let (tf, n) = r.sleb(q)?;
            let (disp, _) = r.sleb(q + n)?;
            chain.push(match tf {
                0 => EhFilter::Cleanup,
                f if f > 0 => EhFilter::Catch { filter: f, type_info: type_entry(f as u64)? },
                f => {
                    let Some(base) = ttype_base else { bail!("LSDA {at:#x}: especificação {f} sem type table") };
                    let mut s = base + (-f - 1) as u64;
                    let mut types = Vec::new();
                    loop {
                        let (idx, n) = r.uleb(s)?;
                        s += n;
                        if idx == 0 {
                            break;
                        }
                        types.push(type_entry(idx)?);
                    }
                    EhFilter::Spec { filter: f, types }
                }
            });
            if disp == 0 {
                break;
            }
            q = (q + n).wrapping_add(disp as u64);
        }
        chains.insert(cs.action, chain);
    }
    Ok(FuncEh { func, lsda: at, lpstart_enc, cs_enc, ttype_enc, ttype_base, call_sites, chains })
}

/// Contagens de auditoria sobre todas as LSDAs.
pub fn stats(eh: &BTreeMap<u64, FuncEh>) -> EhStats {
    let mut st = EhStats { functions: eh.len(), ..Default::default() };
    let mut lps = BTreeSet::new();
    for f in eh.values() {
        st.call_sites += f.call_sites.len();
        for c in &f.call_sites {
            if c.landing_pad != 0 {
                lps.insert(c.landing_pad);
                if c.action == 0 {
                    st.cleanup_only_sites += 1;
                }
            }
        }
        *st.encodings.entry((f.lpstart_enc, f.ttype_enc, f.cs_enc)).or_default() += 1;
        // registros de action contados por call site (como a auditoria da Fase 0)
        for c in &f.call_sites {
            if c.action == 0 {
                continue;
            }
            for flt in &f.chains[&c.action] {
                match flt {
                    EhFilter::Catch { type_info, .. } => {
                        st.filters_pos += 1;
                        *st.type_infos.entry(*type_info).or_default() += 1;
                    }
                    EhFilter::Cleanup => st.filters_zero += 1,
                    EhFilter::Spec { types, .. } => {
                        st.filters_neg += 1;
                        *st.specs.entry(types.clone()).or_default() += 1;
                    }
                }
            }
        }
    }
    st.landing_pads = lps.len();
    st
}
