//! Leitura de `symbols.sqlite` (somente leitura; tabelas `meta`, `functions`, `imports`,
//! `jump_tables`). Todas as consultas têm `ORDER BY` e o resultado vai para `BTreeMap`.

use crate::model::{Func, Input, Meta};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::Path;

fn parse_num(s: &str) -> Result<u64> {
    let s = s.trim();
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => s.parse::<u64>(),
    };
    v.with_context(|| format!("número inválido em meta: {s:?}"))
}

pub fn load(path: &Path) -> Result<Input> {
    if !path.exists() {
        bail!("{} não existe (rode `cargo run -p sc-analyze --release -- index`)", path.display());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("abrindo {}", path.display()))?;

    let mut meta_kv = BTreeMap::new();
    {
        let mut st = db.prepare("SELECT key, value FROM meta ORDER BY key")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            meta_kv.insert(k, v);
        }
    }
    let req = |k: &str| -> Result<u64> {
        parse_num(meta_kv.get(k).with_context(|| format!("meta sem a chave {k:?}"))?)
    };
    let opt = |k: &str| -> Result<Option<u64>> { meta_kv.get(k).map(|v| parse_num(v)).transpose() };
    let import_count = match (opt("import_func_count")?, opt("import_data_count")?) {
        (Some(a), Some(b)) => Some(a + b),
        _ => None,
    };
    let meta = Meta {
        image_base: req("image_base")?,
        text_vmaddr: req("text_vmaddr")?,
        text_size: req("text_size")?,
        functions: opt("functions")?,
        unaligned_functions: opt("unaligned_functions")?,
        jump_tables: opt("jump_tables")?,
        imports: import_count,
        binary_sha256: meta_kv.get("binary_sha256").cloned().unwrap_or_default(),
    };

    let mut funcs = BTreeMap::new();
    {
        let mut st = db.prepare(
            "SELECT addr, size, name, source_path, module, is_aligned16 FROM functions ORDER BY addr",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Func {
                addr: r.get::<_, i64>(0)? as u64,
                size: r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u64,
                name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                source_path: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                module: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                aligned16: r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0,
            })
        })?;
        for row in rows {
            let f = row?;
            if funcs.insert(f.addr, f).is_some() {
                bail!("endereço de função duplicado em functions");
            }
        }
    }

    let mut jump_tables = BTreeMap::new();
    {
        let mut st = db.prepare("SELECT site_addr, func_addr FROM jump_tables ORDER BY site_addr")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))?;
        for row in rows {
            let (s, f) = row?;
            jump_tables.insert(s, f);
        }
    }

    let imports: i64 = db.query_row("SELECT COUNT(*) FROM imports", [], |r| r.get(0))?;

    Ok(Input { meta, funcs, jump_tables, imports: imports as u64 })
}
