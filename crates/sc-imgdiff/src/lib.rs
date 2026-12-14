//! Clean-room PPM image comparator for `open-sc` render parity verification (`--backend gl` vs `--backend wgpu`).
//!
//! Computes:
//! - Per-channel `max_delta`, `mean_abs`, `px_gt1`, `px_gt2`, `px_gt8`
//! - `psnr_rgb` and `psnr_y` (BT.709 luma)
//! - `ssim_y` (Wang et al. 2004, 11x11 Gaussian sigma=1.5) and `ssim_tile_min` (worst 64x64 tile)
//! - Tier A / B / C pass/fail gates

#![forbid(unsafe_code)]

use std::fmt;

/// Raw 8-bit RGB image (`w * h * 3` bytes, row-major top-down).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Parity tier thresholds matching the `open-sc` render parity specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParityTier {
    /// 2D menus, clears, UI quads, Ultralight HTML.
    A,
    /// 3D city scenes (no generated mips / MSAA).
    B,
    /// Frames touching generated mips, MSAA, or provoking-vertex differences.
    C,
}

impl ParityTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "A" | "a" => Some(Self::A),
            "B" | "b" => Some(Self::B),
            "C" | "c" => Some(Self::C),
            _ => None,
        }
    }
}

/// Quantitative diff report between two same-sized RGB8 images.
#[derive(Debug, Clone)]
pub struct DiffMetrics {
    pub width: usize,
    pub height: usize,
    pub identical: bool,
    pub max_delta: u8,
    pub mean_abs: f64,
    pub px_gt1: usize,
    pub px_gt2: usize,
    pub px_gt8: usize,
    pub psnr_rgb: f64,
    pub psnr_y: f64,
    pub ssim_y: f64,
    pub ssim_tile_min: f64,
    pub worst_tile: (usize, usize),
}

impl DiffMetrics {
    /// Evaluates whether the image pair meets the requested parity tier.
    pub fn passes(&self, tier: ParityTier) -> bool {
        let total_px = (self.width * self.height).max(1) as f64;
        let frac_gt8 = (self.px_gt8 as f64) / total_px;
        match tier {
            ParityTier::A => self.max_delta <= 1 && self.px_gt1 == 0,
            ParityTier::B => {
                self.psnr_y >= 45.0
                    && self.ssim_y >= 0.995
                    && self.ssim_tile_min >= 0.98
                    && frac_gt8 <= 0.001
            }
            ParityTier::C => self.psnr_y >= 38.0 && self.ssim_y >= 0.99,
        }
    }

    /// Formats the metrics as compact single-line JSON (zero serde dependency).
    pub fn to_json(&self, tier: ParityTier) -> String {
        let fmt_f = |v: f64| -> String {
            if v.is_infinite() {
                "\"inf\"".to_string()
            } else {
                format!("{v:.5}")
            }
        };
        format!(
            "{{\"w\":{},\"h\":{},\"identical\":{},\"max_delta\":{},\"mean_abs\":{:.5},\
             \"px_gt1\":{},\"px_gt2\":{},\"px_gt8\":{},\"psnr_rgb\":{},\"psnr_y\":{},\
             \"ssim_y\":{:.6},\"ssim_tile_min\":{:.6},\"worst_tile\":[{},{}],\"tier\":\"{}\",\"pass\":{}}}",
            self.width,
            self.height,
            self.identical,
            self.max_delta,
            self.mean_abs,
            self.px_gt1,
            self.px_gt2,
            self.px_gt8,
            fmt_f(self.psnr_rgb),
            fmt_f(self.psnr_y),
            self.ssim_y,
            self.ssim_tile_min,
            self.worst_tile.0,
            self.worst_tile.1,
            tier.as_str(),
            self.passes(tier),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImgError {
    InvalidFormat(&'static str),
    DimensionMismatch { a: (usize, usize), b: (usize, usize) },
}

impl fmt::Display for ImgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) => write!(f, "invalid image format: {msg}"),
            Self::DimensionMismatch { a, b } => {
                write!(f, "dimension mismatch: {}x{} vs {}x{}", a.0, a.1, b.0, b.1)
            }
        }
    }
}

impl std::error::Error for ImgError {}

/// Parses a binary PPM (`P6`, maxval 255) byte slice into an `RgbImage`.
pub fn parse_ppm(bytes: &[u8]) -> Result<RgbImage, ImgError> {
    let mut i = 0usize;
    let next_token = |pos: &mut usize| -> Option<&[u8]> {
        while *pos < bytes.len() {
            let b = bytes[*pos];
            if b == b'#' {
                while *pos < bytes.len() && bytes[*pos] != b'\n' {
                    *pos += 1;
                }
            } else if b.is_ascii_whitespace() {
                *pos += 1;
            } else {
                break;
            }
        }
        if *pos >= bytes.len() {
            return None;
        }
        let start = *pos;
        while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b'#' {
            *pos += 1;
        }
        Some(&bytes[start..*pos])
    };

    let magic = next_token(&mut i).ok_or(ImgError::InvalidFormat("empty file"))?;
    if magic != b"P6" {
        return Err(ImgError::InvalidFormat("expected P6 binary PPM"));
    }
    let w: usize = std::str::from_utf8(next_token(&mut i).ok_or(ImgError::InvalidFormat("missing width"))?)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(ImgError::InvalidFormat("bad width"))?;
    let h: usize = std::str::from_utf8(next_token(&mut i).ok_or(ImgError::InvalidFormat("missing height"))?)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(ImgError::InvalidFormat("bad height"))?;
    let maxv: usize = std::str::from_utf8(next_token(&mut i).ok_or(ImgError::InvalidFormat("missing maxval"))?)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(ImgError::InvalidFormat("bad maxval"))?;
    if maxv != 255 || w == 0 || h == 0 {
        return Err(ImgError::InvalidFormat("unsupported maxval or zero dimensions"));
    }
    if i >= bytes.len() || !bytes[i].is_ascii_whitespace() {
        return Err(ImgError::InvalidFormat("missing header terminator whitespace"));
    }
    i += 1; // single whitespace separator per Netpbm spec
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(3)).ok_or(ImgError::InvalidFormat("size overflow"))?;
    if bytes.len() < i + expected {
        return Err(ImgError::InvalidFormat("truncated pixel payload"));
    }
    Ok(RgbImage {
        width: w,
        height: h,
        data: bytes[i..i + expected].to_vec(),
    })
}

/// Encodes an `RgbImage` as binary PPM (`P6`).
pub fn encode_ppm(img: &RgbImage) -> Vec<u8> {
    let header = format!("P6\n{} {}\n255\n", img.width, img.height);
    let mut out = Vec::with_capacity(header.len() + img.data.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&img.data);
    out
}

/// Generates an amplified difference heatmap (`|delta| * 32`, clamped) as an `RgbImage`.
pub fn make_heatmap(a: &RgbImage, b: &RgbImage) -> Result<RgbImage, ImgError> {
    if a.width != b.width || a.height != b.height {
        return Err(ImgError::DimensionMismatch {
            a: (a.width, a.height),
            b: (b.width, b.height),
        });
    }
    let mut data = Vec::with_capacity(a.data.len());
    for (&ca, &cb) in a.data.iter().zip(b.data.iter()) {
        let d = ca.abs_diff(cb) as u16;
        data.push((d.saturating_mul(32)).min(255) as u8);
    }
    Ok(RgbImage {
        width: a.width,
        height: a.height,
        data,
    })
}

#[inline]
fn luma_bt709(r: u8, g: u8, b: u8) -> f64 {
    0.2126 * (r as f64) + 0.7152 * (g as f64) + 0.0722 * (b as f64)
}

fn gaussian_1d_11() -> [f64; 11] {
    let sigma = 1.5_f64;
    let mut k = [0.0_f64; 11];
    let mut sum = 0.0;
    for (i, slot) in k.iter_mut().enumerate() {
        let x = (i as f64) - 5.0;
        let v = (-0.5 * (x * x) / (sigma * sigma)).exp();
        *slot = v;
        sum += v;
    }
    for slot in &mut k {
        *slot /= sum;
    }
    k
}

fn separable_blur_11(src: &[f64], w: usize, h: usize, k: &[f64; 11]) -> Vec<f64> {
    let mut tmp = vec![0.0_f64; w * h];
    let mut dst = vec![0.0_f64; w * h];
    // Horizontal pass with edge clamp
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kv) in k.iter().enumerate() {
                let sx = (x as isize + ki as isize - 5).clamp(0, w as isize - 1) as usize;
                acc += src[row + sx] * kv;
            }
            tmp[row + x] = acc;
        }
    }
    // Vertical pass with edge clamp
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kv) in k.iter().enumerate() {
                let sy = (y as isize + ki as isize - 5).clamp(0, h as isize - 1) as usize;
                acc += tmp[sy * w + x] * kv;
            }
            dst[y * w + x] = acc;
        }
    }
    dst
}

/// Compares two same-sized RGB8 images and returns PSNR, SSIM, tiled SSIM, and delta counts.
pub fn compare(a: &RgbImage, b: &RgbImage) -> Result<DiffMetrics, ImgError> {
    if a.width != b.width || a.height != b.height {
        return Err(ImgError::DimensionMismatch {
            a: (a.width, a.height),
            b: (b.width, b.height),
        });
    }
    let w = a.width;
    let h = a.height;
    let npix = w * h;

    let mut max_delta: u8 = 0;
    let mut sum_abs: u64 = 0;
    let mut sum_sq_rgb: f64 = 0.0;
    let mut sum_sq_y: f64 = 0.0;
    let mut px_gt1 = 0usize;
    let mut px_gt2 = 0usize;
    let mut px_gt8 = 0usize;

    let mut ya = Vec::with_capacity(npix);
    let mut yb = Vec::with_capacity(npix);

    for p in 0..npix {
        let o = p * 3;
        let dr = a.data[o].abs_diff(b.data[o]);
        let dg = a.data[o + 1].abs_diff(b.data[o + 1]);
        let db = a.data[o + 2].abs_diff(b.data[o + 2]);
        let dmax = dr.max(dg).max(db);
        if dmax > max_delta {
            max_delta = dmax;
        }
        if dmax > 1 {
            px_gt1 += 1;
        }
        if dmax > 2 {
            px_gt2 += 1;
        }
        if dmax > 8 {
            px_gt8 += 1;
        }
        sum_abs += (dr as u64) + (dg as u64) + (db as u64);
        sum_sq_rgb += (dr as f64).powi(2) + (dg as f64).powi(2) + (db as f64).powi(2);

        let la = luma_bt709(a.data[o], a.data[o + 1], a.data[o + 2]);
        let lb = luma_bt709(b.data[o], b.data[o + 1], b.data[o + 2]);
        sum_sq_y += (la - lb).powi(2);
        ya.push(la);
        yb.push(lb);
    }

    let identical = max_delta == 0;
    let mean_abs = (sum_abs as f64) / ((npix * 3).max(1) as f64);
    let mse_rgb = sum_sq_rgb / ((npix * 3).max(1) as f64);
    let mse_y = sum_sq_y / (npix.max(1) as f64);
    let psnr_rgb = if mse_rgb == 0.0 {
        f64::INFINITY
    } else {
        10.0 * ((255.0 * 255.0) / mse_rgb).log10()
    };
    let psnr_y = if mse_y == 0.0 {
        f64::INFINITY
    } else {
        10.0 * ((255.0 * 255.0) / mse_y).log10()
    };

    // Wang et al. 2004 SSIM on luma (separable 11x11 Gaussian sigma=1.5)
    let k = gaussian_1d_11();
    let mu_a = separable_blur_11(&ya, w, h, &k);
    let mu_b = separable_blur_11(&yb, w, h, &k);
    let aa: Vec<f64> = ya.iter().map(|&v| v * v).collect();
    let bb: Vec<f64> = yb.iter().map(|&v| v * v).collect();
    let ab: Vec<f64> = ya.iter().zip(yb.iter()).map(|(&x, &y)| x * y).collect();
    let blur_aa = separable_blur_11(&aa, w, h, &k);
    let blur_bb = separable_blur_11(&bb, w, h, &k);
    let blur_ab = separable_blur_11(&ab, w, h, &k);

    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);

    let mut ssim_map = vec![1.0_f64; npix];
    let mut ssim_sum = 0.0_f64;
    for i in 0..npix {
        let ma = mu_a[i];
        let mb = mu_b[i];
        let sig_a2 = (blur_aa[i] - ma * ma).max(0.0);
        let sig_b2 = (blur_bb[i] - mb * mb).max(0.0);
        let sig_ab = blur_ab[i] - ma * mb;
        let num = (2.0 * ma * mb + c1) * (2.0 * sig_ab + c2);
        let den = (ma * ma + mb * mb + c1) * (sig_a2 + sig_b2 + c2);
        let s = if den > 0.0 { num / den } else { 1.0 };
        ssim_map[i] = s;
        ssim_sum += s;
    }
    let ssim_y = ssim_sum / (npix.max(1) as f64);

    // Minimum mean SSIM across 64x64 tiles so localized rendering glitches cannot hide
    let tile = 64usize;
    let mut ssim_tile_min = 1.0_f64;
    let mut worst_tile = (0usize, 0usize);
    let mut ty = 0;
    while ty < h {
        let y_end = (ty + tile).min(h);
        let mut tx = 0;
        while tx < w {
            let x_end = (tx + tile).min(w);
            let mut tsum = 0.0;
            let mut tcnt = 0usize;
            for y in ty..y_end {
                let row = y * w;
                for x in tx..x_end {
                    tsum += ssim_map[row + x];
                    tcnt += 1;
                }
            }
            let tmean = tsum / (tcnt.max(1) as f64);
            if tmean < ssim_tile_min {
                ssim_tile_min = tmean;
                worst_tile = (tx, ty);
            }
            tx += tile;
        }
        ty += tile;
    }

    Ok(DiffMetrics {
        width: w,
        height: h,
        identical,
        max_delta,
        mean_abs,
        px_gt1,
        px_gt2,
        px_gt8,
        psnr_rgb,
        psnr_y,
        ssim_y,
        ssim_tile_min,
        worst_tile,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient_img(w: usize, h: usize) -> RgbImage {
        let mut data = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                data.push(((x * 255) / w.max(1)) as u8);
                data.push(((y * 255) / h.max(1)) as u8);
                data.push((((x + y) * 127) / (w + h).max(1)) as u8);
            }
        }
        RgbImage { width: w, height: h, data }
    }

    #[test]
    fn ppm_roundtrip_and_identical_passes_all_tiers() {
        let img = gradient_img(64, 64);
        let bytes = encode_ppm(&img);
        let parsed = parse_ppm(&bytes).unwrap();
        assert_eq!(parsed, img);

        let m = compare(&img, &parsed).unwrap();
        assert!(m.identical);
        assert_eq!(m.max_delta, 0);
        assert!(m.psnr_rgb.is_infinite());
        assert!(m.psnr_y.is_infinite());
        assert!((m.ssim_y - 1.0).abs() < 1e-12);
        assert!(m.passes(ParityTier::A));
        assert!(m.passes(ParityTier::B));
        assert!(m.passes(ParityTier::C));
    }

    #[test]
    fn mutation_1px_plus9_fails_tier_a() {
        let a = gradient_img(128, 128);
        let mut b = a.clone();
        b.data[0] = b.data[0].saturating_add(9);
        let m = compare(&a, &b).unwrap();
        assert!(!m.identical);
        assert_eq!(m.max_delta, 9);
        assert_eq!(m.px_gt8, 1);
        assert!(!m.passes(ParityTier::A));
    }

    #[test]
    fn mutation_channel_swap_fails_tier_b() {
        let a = gradient_img(128, 128);
        let mut b = a.clone();
        for px in b.data.chunks_exact_mut(3) {
            px.swap(0, 2);
        }
        let m = compare(&a, &b).unwrap();
        assert!(!m.passes(ParityTier::B));
    }

    #[test]
    fn mutation_localized_artifact_caught_by_tile_ssim() {
        let a = gradient_img(256, 256);
        let mut b = a.clone();
        // Corrupt a single 64x64 tile in bottom-right corner
        for y in 192..256 {
            for x in 192..256 {
                let o = (y * 256 + x) * 3;
                b.data[o] = 255 - b.data[o];
                b.data[o + 1] = 255 - b.data[o + 1];
                b.data[o + 2] = 255 - b.data[o + 2];
            }
        }
        let m = compare(&a, &b).unwrap();
        assert_eq!(m.worst_tile, (192, 192));
        assert!(m.ssim_tile_min < 0.5);
        assert!(!m.passes(ParityTier::B));
    }
}
