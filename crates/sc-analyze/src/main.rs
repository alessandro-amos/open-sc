mod audit;
mod cfg;
mod consts;
mod eh;
mod fixups;
mod fixups_bin;
mod imports;
mod index;
mod lists;
mod macho;
mod overrides;
mod reachability;
mod symtab;
mod types;

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;

const DEFAULT_BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";

fn usage() -> ! {
    eprintln!(
        "uso: sc-analyze <subcomando> [--bin CAMINHO]\n\
         subcomandos:\n  info      segmentos, seções, contagens de símbolos/STABS/fixups\n  audit [DIR]  Fase 0: descida recursiva, ISA, jmp indireto (saída em DIR, padrão out/phase0)\n  index [DIR]  Fase 1: symbols.sqlite + fixups.bin e Gate 1(a,b,c) (saída em DIR, padrão out/phase1)\n  types [--db P] [--data-dir D] [--vptr-trace T] [--out DIR]  Fase 5.1B: tipos, layouts, vtables, FNV, headers\n  reachability [--db P] [--overrides O] [--cov F ...] [--vptr-trace T] [--out DIR]  Tree-shaking estático do grafo de chamadas"
    );
    std::process::exit(2)
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut bin = DEFAULT_BIN.to_string();
    if let Some(p) = args.iter().position(|a| a == "--bin") {
        bin = args.get(p + 1).cloned().unwrap_or_else(|| usage());
        args.drain(p..p + 2);
    }
    let Some(cmd) = args.first().cloned() else { usage() };
    let data = std::fs::read(&bin).with_context(|| format!("lendo {bin}"))?;
    let img = macho::Image::parse(&data)?;
    match cmd.as_str() {
        "info" => info(&img),
        "audit" | "index" => {
            let st = symtab::Symtab::parse(&img);
            let fx = fixups::parse(&img)?;
            let imps = imports::Imports::build(&img, &st, &fx);
            let ov = overrides::Overrides::load(std::path::Path::new("overrides.toml"))?;
            let eh = eh::parse(&img)?;
            let cx = audit::Ctx { img: &img, st: &st, fx: &fx, imps: &imps, ov: &ov, eh: &eh };
            let ok = if cmd == "audit" {
                let out = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_else(|| "out/phase0".into()));
                audit::run(&cx, &out)?
            } else {
                let out = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_else(|| "out/phase1".into()));
                let o = index::run(&cx, &out)?;
                print!("{}{}", o.summary, o.hash_lines());
                o.ok
            };
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        "types" => {
            let st = symtab::Symtab::parse(&img);
            let fx = fixups::parse(&img)?;
            let imps = imports::Imports::build(&img, &st, &fx);
            let o = types::Opts::parse(&bin, &args[1..])?;
            let r = types::run(&img, &imps, &o)?;
            print!("{}", r.summary);
            Ok(())
        }
        "reachability" => {
            let fx = fixups::parse(&img)?;
            let o = reachability::Opts::parse(&args[1..])?;
            let s = reachability::run(&img, &fx, &o)?;
            print!("{s}");
            Ok(())
        }
        _ => bail!("subcomando desconhecido: {cmd}"),
    }
}

fn info(img: &macho::Image) -> Result<()> {
    println!("filetype={} flags={:#x} PIE={}", img.filetype, img.flags, img.flags & consts::MH_PIE != 0);
    for s in &img.segments {
        println!("seg {:<12} vm={:#x} size={:#x} file={:#x}+{:#x}", s.name, s.vmaddr, s.vmsize, s.fileoff, s.filesize);
    }
    for s in &img.sections {
        println!(
            "  sect {:>2} {:<8},{:<20} {:#x} size={:#x} flags={:#x}",
            s.index, s.segname, s.sectname, s.addr, s.size, s.flags
        );
    }
    let st = symtab::Symtab::parse(img);
    let defined = st.all.iter().filter(|n| n.is_defined_sect()).count();
    let undef = st.all.iter().filter(|n| n.is_undef() && n.is_ext()).count();
    println!("nlist={} definidos(N_SECT)={} undefined={} ", st.all.len(), defined, undef);
    println!("stabs {:?}", st.counts);
    println!("funções STABS={} fontes={} objetos={}", st.funs.len(), st.sources.len() - 1, st.objects.len() - 1);
    let fs = img.function_starts();
    let mis = fs.iter().filter(|a| *a & 0xF != 0).count();
    println!("LC_FUNCTION_STARTS={} desalinhadas={}", fs.len(), mis);
    let dic = img.data_in_code();
    let mut dick: BTreeMap<u16, usize> = BTreeMap::new();
    for d in &dic {
        *dick.entry(d.2).or_default() += 1;
    }
    println!("LC_DATA_IN_CODE={} por tipo={:?}", dic.len(), dick);
    let fx = fixups::parse(img)?;
    println!(
        "fixups: rebases={} binds={} lazy={} weak={} total={} strong_defs={}",
        fx.rebases.len(),
        fx.count(fixups::BindKind::Normal),
        fx.count(fixups::BindKind::Lazy),
        fx.count(fixups::BindKind::Weak),
        fx.rebases.len() + fx.binds.len(),
        fx.strong_defs.len()
    );
    let text = img.text();
    let to_text = fx.rebases.iter().filter(|r| img.u64_at(r.addr).is_some_and(|v| text.contains(v))).count();
    println!("rebases apontando para __text={to_text}");
    let imps = imports::Imports::build(img, &st, &fx);
    println!("stubs={} slots={} data_binds={}", imps.stubs.len(), imps.slots.len(), imps.data_binds.len());
    Ok(())
}
