use std::fs;
use std::process::ExitCode;

use sc_imgdiff::{ParityTier, compare, encode_ppm, make_heatmap, parse_ppm};

fn usage() {
    eprintln!("usage: sc-imgdiff <A.ppm> <B.ppm> [--tier A|B|C] [--heatmap out.ppm] [--json]");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        usage();
        return ExitCode::from(2);
    }
    let path_a = &args[0];
    let path_b = &args[1];
    let mut tier = ParityTier::B;
    let mut heatmap_out: Option<String> = None;
    let mut json = false;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--tier" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| ParityTier::parse(s)) else {
                    eprintln!("sc-imgdiff: invalid --tier (expected A, B, or C)");
                    return ExitCode::from(2);
                };
                tier = v;
            }
            "--heatmap" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("sc-imgdiff: --heatmap requires path");
                    return ExitCode::from(2);
                };
                heatmap_out = Some(v.clone());
            }
            "--json" => json = true,
            other => {
                eprintln!("sc-imgdiff: unknown arg {other}");
                usage();
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let bytes_a = match fs::read(path_a) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("sc-imgdiff: read {path_a}: {e}");
            return ExitCode::from(2);
        }
    };
    let bytes_b = match fs::read(path_b) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("sc-imgdiff: read {path_b}: {e}");
            return ExitCode::from(2);
        }
    };
    let img_a = match parse_ppm(&bytes_a) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sc-imgdiff: parse {path_a}: {e}");
            return ExitCode::from(2);
        }
    };
    let img_b = match parse_ppm(&bytes_b) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sc-imgdiff: parse {path_b}: {e}");
            return ExitCode::from(2);
        }
    };

    let m = match compare(&img_a, &img_b) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("sc-imgdiff: {e}");
            return ExitCode::from(2);
        }
    };

    if let Some(hp) = heatmap_out {
        if let Ok(hm) = make_heatmap(&img_a, &img_b) {
            if let Err(e) = fs::write(&hp, encode_ppm(&hm)) {
                eprintln!("sc-imgdiff: write heatmap {hp}: {e}");
                return ExitCode::from(2);
            }
        }
    }

    if json {
        println!("{}", m.to_json(tier));
    } else {
        println!(
            "sc-imgdiff {}x{} tier={} pass={} identical={} max_delta={} psnr_y={:.2}dB ssim_y={:.5} tile_min={:.5}",
            m.width,
            m.height,
            tier.as_str(),
            m.passes(tier),
            m.identical,
            m.max_delta,
            m.psnr_y,
            m.ssim_y,
            m.ssim_tile_min
        );
    }

    if m.passes(tier) { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
