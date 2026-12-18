//! The look-regression check: `--check <dir>` compares each still with the
//! approved one of the same name, by colour difference, so a change to the
//! tracer, the rig or the tone that moves the picture fails loudly.
//!
//! Both images are box-filtered to a coarse grid first (noise, sample count
//! and resolution then hardly matter; a 16-spp, undenoised render checks
//! against a 256-spp approved one) and compared in CIELAB (ΔE*76). A still
//! fails when the mean ΔE or the 99th percentile cell passes its limit.
//!
//! The defaults (mean 0.6, p99 2.5) are for 64 spp with `--denoise off`,
//! measured on the Lymb hero, side and detail shots, both themes, against
//! 256 spp OIDN on one Mac: an unchanged look reads mean ≤ 0.41, p99 ≤ 2.11;
//! every light ×0.9 reads p99 ≥ 2.60 on every shot, so a 10 % light change
//! fails. The margin is thin: on another GPU, check an unchanged render
//! first and retune with `--max-de`. At 16 spp the noise (p99 up to 4.8)
//! hides a 10 % change.

use std::path::Path;

/// Grid cells across the longer side.
const GRID: usize = 48;

/// Limits for one comparison.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Mean ΔE over the grid.
    pub mean: f64,
    /// The 99th percentile cell's ΔE.
    pub p99: f64,
}

/// What one comparison found.
pub struct Verdict {
    pub mean: f64,
    pub p99: f64,
    pub pass: bool,
}

/// Compare `rgb` (8-bit sRGB, `w`×`h`) with the approved PNG at `approved`.
pub fn compare(
    rgb: &[u8],
    w: usize,
    h: usize,
    approved: &Path,
    lim: Limits,
) -> Result<Verdict, String> {
    let (rw, rh, refpx) = read_png(approved)?;
    if (rw * h).abs_diff(rh * w) > rw.max(rh) {
        return Err(format!(
            "{}: {rw}x{rh}, not the aspect of the {w}x{h} render",
            approved.display()
        ));
    }
    let (gw, gh) = if w >= h {
        (GRID, (GRID * h / w).max(1))
    } else {
        ((GRID * w / h).max(1), GRID)
    };
    let a = grid_lab(rgb, w, h, gw, gh);
    let b = grid_lab(&refpx, rw, rh, gw, gh);
    let mut d: Vec<f64> = a
        .iter()
        .zip(&b)
        .map(|(p, q)| {
            ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
        })
        .collect();
    let mean = d.iter().sum::<f64>() / d.len() as f64;
    d.sort_by(f64::total_cmp);
    let p99 = d[((d.len() - 1) as f64 * 0.99).round() as usize];
    Ok(Verdict {
        mean,
        p99,
        pass: mean <= lim.mean && p99 <= lim.p99,
    })
}

/// Box-filter 8-bit sRGB into a `gw`×`gh` grid, averaged in linear light,
/// then to CIELAB (D65).
fn grid_lab(px: &[u8], w: usize, h: usize, gw: usize, gh: usize) -> Vec<[f64; 3]> {
    let mut sum = vec![[0.0f64; 4]; gw * gh];
    for y in 0..h {
        let gy = y * gh / h;
        for x in 0..w {
            let gx = x * gw / w;
            let s = &mut sum[gy * gw + gx];
            for j in 0..3 {
                s[j] += decode(px[(y * w + x) * 3 + j] as f64 / 255.0);
            }
            s[3] += 1.0;
        }
    }
    sum.iter()
        .map(|s| lab([s[0] / s[3], s[1] / s[3], s[2] / s[3]]))
        .collect()
}

fn decode(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn lab(c: [f64; 3]) -> [f64; 3] {
    let x = (0.4124 * c[0] + 0.3576 * c[1] + 0.1805 * c[2]) / 0.95047;
    let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let z = (0.0193 * c[0] + 0.1192 * c[1] + 0.9505 * c[2]) / 1.08883;
    let f = |t: f64| {
        if t > 216.0 / 24389.0 {
            t.cbrt()
        } else {
            (24389.0 / 27.0 * t + 16.0) / 116.0
        }
    };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// An approved still as 8-bit RGB, whatever its depth (the stills are
/// 16-bit).
fn read_png(path: &Path) -> Result<(usize, usize, Vec<u8>), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::STRIP_16 | png::Transformations::EXPAND);
    let mut r = dec
        .read_info()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("png too large")?];
    let info = r
        .next_frame(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Grayscale => 1,
        // A transparent still has no page under it to compare against.
        png::ColorType::Rgba | png::ColorType::GrayscaleAlpha => {
            return Err(format!(
                "{}: has alpha; approve stills that are already over the page",
                path.display()
            ));
        }
        png::ColorType::Indexed => return Err(format!("{}: indexed after EXPAND", path.display())),
    };
    let px = (0..w * h)
        .flat_map(|i| {
            let p = &buf[i * ch..];
            if ch < 3 {
                [p[0]; 3]
            } else {
                [p[0], p[1], p[2]]
            }
        })
        .collect();
    Ok((w, h, px))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_is_l100_and_grey_is_neutral() {
        let w = lab([1.0; 3]);
        assert!((w[0] - 100.0).abs() < 0.05 && w[1].abs() < 0.05 && w[2].abs() < 0.05);
        let g = lab([0.2; 3]);
        assert!(g[1].abs() < 0.05 && g[2].abs() < 0.05);
    }
}
