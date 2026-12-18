//! Denoising the stills: Intel Open Image Denoise when a copy is on the
//! machine (what Cycles uses), kosm's own edge-aware à-trous otherwise.
//!
//! OIDN is loaded at run time rather than linked, so the binary builds
//! anywhere and uses whatever copy there is: `$VCAD_OIDN` (the dylib's path),
//! Homebrew's, or the one Blender ships. It is guided by the first hit's
//! albedo and normal, averaged over the samples like the colour.

use std::ffi::{c_char, c_void, CString};
use std::path::PathBuf;

use kosm_render::pathtrace::{denoise as atrous, Film, PathTraceOptions};

/// Which denoiser to run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// OIDN when a copy is found, else à-trous.
    Auto,
    /// OIDN or fail.
    Oidn,
    /// kosm's à-trous, even with OIDN installed.
    Atrous,
    /// No denoising.
    Off,
}

/// What the pass ended up using, for the log line.
pub enum Used {
    Oidn(PathBuf),
    Atrous,
}

/// The averaged frame and its guides, every buffer `w * h` pixels.
pub struct Frame<'a> {
    pub w: usize,
    pub h: usize,
    /// Premultiplied linear colour, 3 per pixel.
    pub rgb: &'a mut [f32],
    /// Coverage (the product's, and the floor's shadow), 1 per pixel.
    pub alpha: &'a mut [f32],
    pub albedo: &'a [f32],
    pub normal: &'a [f32],
    pub depth: &'a [f32],
    /// Per-pixel variance of the mean's luminance, for the à-trous fallback.
    pub variance: &'a [f32],
    /// The same for coverage.
    pub alpha_variance: &'a [f32],
}

/// Denoise the colour and the coverage in place.
pub fn run(mode: Mode, mut f: Frame<'_>) -> Result<Used, String> {
    let path = match mode {
        Mode::Auto | Mode::Oidn => oidn_path(),
        _ => None,
    };
    if mode == Mode::Oidn && path.is_none() {
        return Err("--denoise oidn: no OIDN found (set VCAD_OIDN)".into());
    }
    if let Some(path) = path {
        match oidn(&path, &mut f) {
            Ok(()) => return Ok(Used::Oidn(path)),
            Err(e) if mode == Mode::Oidn => return Err(format!("OIDN: {e}")),
            Err(e) => eprintln!(
                "studio-stills: OIDN at {} failed ({e}); using à-trous",
                path.display()
            ),
        }
    }
    let n = f.w * f.h;
    let opts = PathTraceOptions::default();
    // Colour, then coverage dressed as a grey image (the floor shadow's
    // noise is all in its coverage).
    let mut film = Film {
        width: f.w as u32,
        height: f.h as u32,
        rgb: f.rgb.to_vec(),
        alpha: f.alpha.to_vec(),
        normal: f.normal.to_vec(),
        depth: f.depth.to_vec(),
        albedo: f.albedo.to_vec(),
        variance: f.variance.to_vec(),
    };
    atrous(&mut film, &opts);
    f.rgb.copy_from_slice(&film.rgb);
    film.rgb = (0..n).flat_map(|i| [f.alpha[i]; 3]).collect();
    film.albedo = vec![1.0; n * 3];
    film.variance = f.alpha_variance.to_vec();
    // The catcher's shadow is ground the camera ray "missed" (depth 0), which
    // à-trous would pass through untouched; for coverage, every pixel is
    // surface, the ground facing up.
    for i in 0..n {
        if film.depth[i] <= 0.0 {
            film.depth[i] = 1.0;
            film.normal[i * 3..i * 3 + 3].copy_from_slice(&[0.0, 0.0, 1.0]);
        }
    }
    atrous(&mut film, &opts);
    for i in 0..n {
        f.alpha[i] = film.rgb[i * 3].clamp(0.0, 1.0);
    }
    Ok(Used::Atrous)
}

fn oidn_path() -> Option<PathBuf> {
    let candidates = [
        std::env::var_os("VCAD_OIDN").map(PathBuf::from),
        Some(PathBuf::from("/opt/homebrew/lib/libOpenImageDenoise.dylib")),
        Some(PathBuf::from("/usr/local/lib/libOpenImageDenoise.so")),
        Some(PathBuf::from(
            "/Applications/Blender.app/Contents/Resources/lib/libOpenImageDenoise.dylib",
        )),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

// OIDN 2.x's C API, the handful of calls this needs.
// The CPU device: the images are host memory, which a GPU device (Metal on a
// Mac) cannot read in place.
const DEVICE_CPU: i32 = 1;
const FORMAT_FLOAT3: i32 = 3;

type Handle = *mut c_void;

fn oidn(path: &PathBuf, f: &mut Frame<'_>) -> Result<(), String> {
    // SAFETY: the library is OIDN 2.x (checked by its symbols resolving); every
    // call below follows its C API, and the images outlive the filters.
    unsafe {
        let lib = libloading::Library::new(path).map_err(|e| e.to_string())?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {
                *lib.get::<$ty>($name).map_err(|e| e.to_string())?
            };
        }
        let new_device = sym!(b"oidnNewDevice\0", unsafe extern "C" fn(i32) -> Handle);
        let commit_device = sym!(b"oidnCommitDevice\0", unsafe extern "C" fn(Handle));
        let device_error = sym!(
            b"oidnGetDeviceError\0",
            unsafe extern "C" fn(Handle, *mut *const c_char) -> i32
        );
        let new_filter = sym!(
            b"oidnNewFilter\0",
            unsafe extern "C" fn(Handle, *const c_char) -> Handle
        );
        let set_image = sym!(
            b"oidnSetSharedFilterImage\0",
            unsafe extern "C" fn(
                Handle,
                *const c_char,
                *mut c_void,
                i32,
                usize,
                usize,
                usize,
                usize,
                usize,
            )
        );
        let set_bool = sym!(
            b"oidnSetFilterBool\0",
            unsafe extern "C" fn(Handle, *const c_char, bool)
        );
        let commit_filter = sym!(b"oidnCommitFilter\0", unsafe extern "C" fn(Handle));
        let execute = sym!(b"oidnExecuteFilter\0", unsafe extern "C" fn(Handle));
        let release_filter = sym!(b"oidnReleaseFilter\0", unsafe extern "C" fn(Handle));
        let release_device = sym!(b"oidnReleaseDevice\0", unsafe extern "C" fn(Handle));

        let check = |dev: Handle| -> Result<(), String> {
            let mut msg: *const c_char = std::ptr::null();
            if device_error(dev, &mut msg) != 0 {
                let s = if msg.is_null() {
                    "unknown error".to_string()
                } else {
                    std::ffi::CStr::from_ptr(msg).to_string_lossy().into_owned()
                };
                return Err(s);
            }
            Ok(())
        };
        let dev = new_device(DEVICE_CPU);
        if dev.is_null() {
            return Err("no device".into());
        }
        commit_device(dev);
        check(dev)?;

        let c = |s: &str| CString::new(s).unwrap();
        let (w, h) = (f.w, f.h);
        let n = w * h;
        let mut out_rgb = vec![0f32; n * 3];
        let albedo = f.albedo.to_vec();
        let normal = f.normal.to_vec();
        let run_filter =
            |color: &mut [f32], out: &mut [f32], hdr: bool, aux: bool| -> Result<(), String> {
                let filter = new_filter(dev, c("RT").as_ptr());
                set_image(
                    filter,
                    c("color").as_ptr(),
                    color.as_mut_ptr().cast(),
                    FORMAT_FLOAT3,
                    w,
                    h,
                    0,
                    0,
                    0,
                );
                if aux {
                    set_image(
                        filter,
                        c("albedo").as_ptr(),
                        albedo.as_ptr() as *mut c_void,
                        FORMAT_FLOAT3,
                        w,
                        h,
                        0,
                        0,
                        0,
                    );
                    set_image(
                        filter,
                        c("normal").as_ptr(),
                        normal.as_ptr() as *mut c_void,
                        FORMAT_FLOAT3,
                        w,
                        h,
                        0,
                        0,
                        0,
                    );
                }
                set_image(
                    filter,
                    c("output").as_ptr(),
                    out.as_mut_ptr().cast(),
                    FORMAT_FLOAT3,
                    w,
                    h,
                    0,
                    0,
                    0,
                );
                set_bool(filter, c("hdr").as_ptr(), hdr);
                commit_filter(filter);
                execute(filter);
                let r = check(dev);
                release_filter(filter);
                r
            };
        let mut rgb = f.rgb.to_vec();
        run_filter(&mut rgb, &mut out_rgb, true, true)?;
        let mut cov: Vec<f32> = (0..n).flat_map(|i| [f.alpha[i]; 3]).collect();
        let mut out_cov = vec![0f32; n * 3];
        run_filter(&mut cov, &mut out_cov, false, true)?;
        release_device(dev);

        f.rgb.copy_from_slice(&out_rgb);
        for i in 0..n {
            f.alpha[i] = out_cov[i * 3].clamp(0.0, 1.0);
        }
        Ok(())
    }
}
