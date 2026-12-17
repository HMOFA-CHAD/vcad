//! Studio stills: the shop's product images, rendered by the same tracer,
//! rig and tone the live viewer uses (see `vcad_viewer_wasm::studio`).
//!
//! ```text
//! studio-stills <scene dir> <out dir> [--colorway id] [--tool id]
//!               [--shots hero,front,side,top,detail] [--themes dark,light]
//!               [--samples 256] [--width 1800] [--match viewer]
//! ```
//!
//! Per shot and theme it writes `<shot>-<theme>.png`, a 16-bit master already
//! laid over the page colour, and `<shot>-<theme>.webp` (quality 88, through
//! `cwebp`). `--check <dir>` compares each with the approved still of the
//! same name (see `look`) and exits 1 if the look moved. The camera rules are muni-shop's
//! (`docs/plans/2026-12-17-product-images-design.md`): angles from the
//! product's heading (the base yaw), a 36 mm-wide sensor, 6:5, and the
//! product filling 84 % of the limiting side. `--match viewer` uses the
//! scene's own viewer camera instead, for side-by-sides with the live page.
//! The mean is denoised: `--denoise auto` (the default) uses OIDN when a copy
//! is installed and kosm's à-trous otherwise; `oidn` and `atrous` insist on
//! one; `off` keeps the raw mean, the machine-independent choice for tests.

mod denoise;
mod look;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use kosm_render::gpu::{GpuCamera, GpuContext, GpuRenderState, RayTracePipeline};
use kosm_render::tone::Tone;
use serde_json::Value;
use vcad_viewer_wasm::rig::{Rig, Rigid, NODE_BYTES, TRIANGLE_BYTES};
use vcad_viewer_wasm::scene::{self, SlabScene};
use vcad_viewer_wasm::studio::{Studio, Theme};

/// Azimuth from the product's heading and elevation (deg), lens (mm), and
/// whether the fit is the whole product or the tool end.
const SHOTS: [(&str, f64, f64, f64, bool); 5] = [
    ("hero", -30.0, 18.0, 85.0, false),
    ("front", 0.0, 4.0, 135.0, false),
    ("side", -90.0, 4.0, 135.0, false),
    ("top", -90.0, 89.5, 135.0, false),
    ("detail", -15.0, 22.0, 100.0, true),
];
const FILL: f64 = 0.84;

type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: V3, k: f64) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm(a: V3) -> V3 {
    scale(a, 1.0 / dot(a, a).sqrt())
}
fn f32x3(a: V3) -> [f32; 3] {
    a.map(|v| v as f32)
}

struct Args {
    scene: PathBuf,
    out: PathBuf,
    colorway: Option<String>,
    tool: Option<String>,
    shots: Vec<String>,
    themes: Vec<String>,
    samples: u32,
    width: u32,
    match_viewer: bool,
    denoise: denoise::Mode,
    /// Approved stills to check each render against (`--check`).
    check: Option<PathBuf>,
    limits: look::Limits,
}

fn args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mut pos = Vec::new();
    let mut a = Args {
        scene: PathBuf::new(),
        out: PathBuf::new(),
        colorway: None,
        tool: None,
        shots: vec!["hero".into()],
        themes: vec!["dark".into(), "light".into()],
        samples: 256,
        width: 1800,
        match_viewer: false,
        denoise: denoise::Mode::Auto,
        check: None,
        limits: look::Limits {
            mean: 0.6,
            p99: 2.5,
        },
    };
    let list = |s: String| s.split(',').map(str::to_owned).collect::<Vec<_>>();
    while let Some(k) = it.next() {
        let mut val = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--colorway" => a.colorway = Some(val()?),
            "--tool" => a.tool = Some(val()?),
            "--shots" => a.shots = list(val()?),
            "--themes" => a.themes = list(val()?),
            "--samples" => a.samples = val()?.parse().map_err(|e| format!("--samples: {e}"))?,
            "--width" => a.width = val()?.parse().map_err(|e| format!("--width: {e}"))?,
            "--match" => a.match_viewer = val()? == "viewer",
            "--denoise" => {
                a.denoise = match val()?.as_str() {
                    "auto" => denoise::Mode::Auto,
                    "oidn" => denoise::Mode::Oidn,
                    "atrous" => denoise::Mode::Atrous,
                    "off" => denoise::Mode::Off,
                    m => return Err(format!("--denoise {m:?}: auto, oidn, atrous or off")),
                }
            }
            "--check" => a.check = Some(PathBuf::from(val()?)),
            "--max-de" => {
                let v = val()?;
                let (m, p) = v.split_once(',').ok_or("--max-de <mean>,<p99>")?;
                a.limits = look::Limits {
                    mean: m.parse().map_err(|e| format!("--max-de: {e}"))?,
                    p99: p.parse().map_err(|e| format!("--max-de: {e}"))?,
                };
            }
            _ if k.starts_with("--") => return Err(format!("unknown option {k}")),
            _ => pos.push(PathBuf::from(k)),
        }
    }
    let [scene, out] = <[PathBuf; 2]>::try_from(pos)
        .map_err(|_| "usage: studio-stills <scene dir> <out dir> [options]".to_string())?;
    a.scene = scene;
    a.out = out;
    Ok(a)
}

/// One slab chunk as the manifest describes it: gzip'd, byte-shuffled by
/// stride, and a known length.
fn chunk(dir: &Path, part: &Value) -> Result<Vec<u8>, String> {
    let url = part["url"].as_str().ok_or("chunk without a url")?;
    let raw = std::fs::read(dir.join(url)).map_err(|e| format!("{url}: {e}"))?;
    let mut bytes = Vec::new();
    if raw.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(&raw[..])
            .read_to_end(&mut bytes)
            .map_err(|e| format!("{url}: {e}"))?;
    } else {
        bytes = raw;
    }
    if part["filter"] == "shuffle" {
        let stride = part["stride"].as_u64().ok_or("shuffle without a stride")? as usize;
        let n = bytes.len() / stride;
        let mut out = vec![0u8; bytes.len()];
        for b in 0..stride {
            for i in 0..n {
                out[i * stride + b] = bytes[b * n + i];
            }
        }
        bytes = out;
    }
    let want = part["bytes"].as_u64().unwrap_or(0) as usize;
    if bytes.len() != want {
        return Err(format!("{url}: {} bytes, expected {want}", bytes.len()));
    }
    Ok(bytes)
}

fn v3(v: &Value) -> V3 {
    [0, 1, 2].map(|k| v[k].as_f64().unwrap_or(0.0))
}

/// The scene, posed at its authored joint values, ready to upload; plus what
/// the camera rules and the rig need.
struct Loaded {
    packed: SlabScene,
    /// Posed vertices of what is shown, and of the tool end (wrist + tool).
    all: Vec<V3>,
    tool_end: Vec<V3>,
    /// Rest-pose bounds of what is shown (what the viewer sizes its rig by).
    lo: V3,
    hi: V3,
    heading: f64,
    manifest: Value,
}

fn load(a: &Args) -> Result<Loaded, String> {
    let m: Value = serde_json::from_slice(
        &std::fs::read(a.scene.join("scene.json")).map_err(|e| format!("scene.json: {e}"))?,
    )
    .map_err(|e| format!("scene.json: {e}"))?;
    if m["format"] != "vcad-viewer-scene" || m["version"] != 1 {
        return Err("not a vcad-viewer-scene v1 manifest".into());
    }
    let slabs = &m["slabs"];
    let mut nodes = vec![0u8; slabs["nodes"]["capacity"].as_u64().unwrap_or(0) as usize];
    let mut triangles = vec![0u8; slabs["triangles"]["capacity"].as_u64().unwrap_or(0) as usize];
    let n = chunk(&a.scene, &slabs["nodes"])?;
    nodes[..n.len()].copy_from_slice(&n);
    let t = chunk(&a.scene, &slabs["triangles"])?;
    let baked_tris = t.len();
    triangles[..t.len()].copy_from_slice(&t);
    let tool = match &a.tool {
        Some(id) if m["tools"].get(id).is_some() => Some(id.clone()),
        Some(id) => return Err(format!("this scene has no tool {id:?}")),
        None => None,
    };
    let mut tool_tris = 0..0;
    if let Some(id) = &tool {
        let tm = &m["tools"][id];
        for (k, slab) in [("nodes", &mut nodes), ("triangles", &mut triangles)] {
            let c = chunk(&a.scene, &tm[k])?;
            let at = tm[k]["offset"].as_u64().unwrap_or(0) as usize;
            slab.get_mut(at..at + c.len())
                .ok_or(format!("tool {id} {k} chunk does not fit"))?
                .copy_from_slice(&c);
            if k == "triangles" {
                tool_tris = at..at + c.len();
            }
        }
    }

    let links: Vec<f32> = m["links"]
        .as_array()
        .ok_or("no links")?
        .iter()
        .flat_map(|l| {
            let (lo, hi) = (l["range"][0].as_f64(), l["range"][1].as_f64());
            let axis = v3(&l["axis"]);
            let o = v3(&l["origin"]);
            [
                l["parent"].as_f64().unwrap_or(-1.0),
                axis[0],
                axis[1],
                axis[2],
                o[0],
                o[1],
                o[2],
                lo.unwrap_or(0.0).to_radians(),
                hi.unwrap_or(0.0).to_radians(),
            ]
            .map(|v| v as f32)
        })
        .collect();
    let insts = m["instances"].as_array().ok_or("no instances")?;
    let shown = |n: &Value| -> bool {
        match n.get("tool") {
            _ if n["name"] == "desk" => false,
            None => true,
            Some(Value::Null) => tool.is_none(),
            Some(t) => t.as_str() == tool.as_deref(),
        }
    };
    let instances: Vec<f32> = insts
        .iter()
        .flat_map(|n| {
            let lo = v3(&n["bounds"][0]);
            let hi = v3(&n["bounds"][1]);
            [
                n["link"].as_f64().unwrap_or(-1.0),
                n["root"].as_f64().unwrap_or(0.0),
                lo[0],
                lo[1],
                lo[2],
                hi[0],
                hi[1],
                hi[2],
                if shown(n) { 1.0 } else { 0.0 },
            ]
            .map(|v| v as f32)
        })
        .collect();
    let mut rig = Rig::from_flat(&links, &instances)?;
    let mut heading = 0.0;
    for j in m["joints"].as_array().into_iter().flatten() {
        let deg = j["value"].as_f64().unwrap_or(0.0);
        rig.set_angle(j["link"].as_u64().unwrap_or(0) as usize, deg.to_radians());
        if j["name"].as_str().is_some_and(|s| s.starts_with("J1")) {
            heading = deg;
        }
    }
    let ways = m["colorways"].as_object().ok_or("no colourways")?;
    let way = a
        .colorway
        .clone()
        .or_else(|| m["defaultColorway"].as_str().map(str::to_owned))
        .unwrap_or_else(|| ways.keys().next().cloned().unwrap_or_default());
    let per_way = m["materials"].as_array().map_or(0, Vec::len);
    let wi = ways
        .keys()
        .position(|k| *k == way)
        .ok_or(format!("no colourway {way:?}"))?;
    rig.set_material_base((wi * per_way) as u32);
    let materials: Vec<f32> = ways
        .values()
        .flat_map(|rows| rows.as_array().cloned().unwrap_or_default())
        .flat_map(|row| (0..8).map(move |k| row[k].as_f64().unwrap_or(0.0) as f32))
        .collect();
    let records = rig.records();
    nodes[..records.len()].copy_from_slice(&records);
    debug_assert_eq!(records.len() % NODE_BYTES, 0);

    // Posed vertices, for the camera's fit.
    let poses = rig.fk();
    let pose_of = |i: usize| match insts[i]["link"].as_u64() {
        Some(l) => poses[l as usize],
        None => Rigid::IDENTITY,
    };
    let tool_index = tool
        .as_ref()
        .and_then(|id| insts.iter().position(|n| n["tool"].as_str() == Some(id)));
    let (mut all, mut tool_end) = (Vec::new(), Vec::new());
    let f = |b: &[u8], o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as f64;
    for (k, rec) in triangles.as_chunks::<TRIANGLE_BYTES>().0.iter().enumerate() {
        let at = k * TRIANGLE_BYTES;
        let in_tool = tool_tris.contains(&at);
        if at >= baked_tris && !in_tool {
            break;
        }
        let i = if in_tool {
            match tool_index {
                Some(i) => i,
                None => continue,
            }
        } else {
            u32::from_le_bytes(rec[52..56].try_into().unwrap()) as usize
        };
        let Some(n) = insts.get(i) else { continue };
        if !shown(n) || k % 7 != 0 {
            continue;
        }
        let pose = pose_of(i);
        let near_tool = in_tool || n["name"] == "wrist";
        for o in [0, 16, 32] {
            let p = pose.apply([f(rec, o), f(rec, o + 4), f(rec, o + 8)]);
            all.push(p);
            if near_tool {
                tool_end.push(p);
            }
        }
    }
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for n in insts.iter().filter(|n| shown(n)) {
        let (a, b) = (v3(&n["bounds"][0]), v3(&n["bounds"][1]));
        for k in 0..3 {
            lo[k] = lo[k].min(a[k]);
            hi[k] = hi[k].max(b[k]);
        }
    }
    let packed = SlabScene {
        nodes,
        triangles,
        materials: scene::materials_from_flat(&materials)?,
        lights: Vec::new(),
    };
    packed.validate()?;
    Ok(Loaded {
        packed,
        all,
        tool_end,
        lo,
        hi,
        heading,
        manifest: m,
    })
}

struct Shot {
    eye: V3,
    target: V3,
    up: V3,
    /// Vertical field of view, radians.
    fov: f64,
    width: u32,
    height: u32,
}

/// muni-shop's camera rule: look along the shot's direction at the fitted
/// points' box centre, back off until they fill [`FILL`] of the limiting
/// side, then slide sideways so their projection sits centred (the
/// translation a lens shift would otherwise do).
fn rule_camera(pts: &[V3], az: f64, el: f64, lens: f64, width: u32) -> Shot {
    let height = (width as f64 * 5.0 / 6.0).round() as u32;
    let (lo, hi) = pts.iter().fold(
        ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
        |(mut lo, mut hi), p| {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
            (lo, hi)
        },
    );
    let c = scale(add(lo, hi), 0.5);
    let (a, e) = (az.to_radians(), el.to_radians());
    let d = [e.cos() * a.cos(), e.cos() * a.sin(), e.sin()];
    let up = if el < 80.0 {
        [0.0, 0.0, 1.0]
    } else {
        [-1.0, 0.0, 0.0]
    };
    let f = scale(d, -1.0);
    let r = norm(cross(f, up));
    let u = cross(r, f);
    let half_w = 18.0 / lens;
    let half_h = half_w * 5.0 / 6.0;
    let spans = |eye: V3| {
        let (mut x0, mut x1, mut y0, mut y1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for p in pts {
            let q = sub(*p, eye);
            let z = dot(q, f);
            let (x, y) = (dot(q, r) / z, dot(q, u) / z);
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        (x0, x1, y0, y1)
    };
    let mut dist = dot(sub(hi, lo), sub(hi, lo)).sqrt() * 3.0;
    let mut shift = [0.0; 3];
    for round in 0..60 {
        let eye = add(add(c, scale(d, dist)), shift);
        let (x0, x1, y0, y1) = spans(eye);
        let fill = ((x1 - x0) / (2.0 * half_w)).max((y1 - y0) / (2.0 * half_h));
        dist *= fill / FILL;
        if round >= 40 {
            let (xc, yc) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            shift = add(shift, add(scale(r, xc * dist), scale(u, yc * dist)));
        }
    }
    let eye = add(add(c, scale(d, dist)), shift);
    Shot {
        eye,
        target: add(eye, f),
        up,
        fov: 2.0 * half_h.atan(),
        width,
        height,
    }
}

/// The live viewer's own camera, at the shot's angles.
fn viewer_camera(m: &Value, az: f64, el: f64, width: u32) -> Shot {
    let cam = &m["camera"];
    let t = v3(&cam["target"]);
    let dist = cam["distance"].as_f64().unwrap_or(1000.0);
    let aspect = cam["aspect"].as_f64().unwrap_or(1.2);
    let (a, e) = (az.to_radians(), el.to_radians());
    let eye = add(
        t,
        scale([e.cos() * a.cos(), e.cos() * a.sin(), e.sin()], dist),
    );
    Shot {
        eye,
        target: t,
        up: [0.0, 0.0, 1.0],
        fov: cam["fov"].as_f64().unwrap_or(34.0).to_radians(),
        width,
        height: (width as f64 / aspect).round() as u32,
    }
}

fn encode_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("studio-stills: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let a = args()?;
    std::fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
    let scene = load(&a)?;
    let ctx = GpuContext::init_blocking().map_err(|e| e.to_string())?;
    let pipeline = RayTracePipeline::new(ctx, &scene::module()).map_err(|e| e.to_string())?;
    let center = scale(add(scene.lo, scene.hi), 0.5);
    let diagonal = dot(sub(scene.hi, scene.lo), sub(scene.hi, scene.lo)).sqrt();
    let per_metre = match scene.manifest["units"].as_str() {
        Some("m") => 1.0,
        Some("cm") => 100.0,
        _ => 1000.0,
    };

    let mut failed = false;
    for name in &a.shots {
        let &(_, az, el, lens, tool_fit) = SHOTS
            .iter()
            .find(|s| s.0 == name)
            .ok_or(format!("no shot {name:?}"))?;
        let az = az + scene.heading;
        let shot = if a.match_viewer {
            viewer_camera(&scene.manifest, az, el, a.width)
        } else {
            let pts = if tool_fit && !scene.tool_end.is_empty() {
                &scene.tool_end
            } else {
                &scene.all
            };
            rule_camera(pts, az, el, lens, a.width)
        };
        let mut res = pipeline.resident_scene(ctx, &scene.packed, shot.width, shot.height);
        let camera = GpuCamera::new(
            f32x3(shot.eye),
            f32x3(shot.target),
            f32x3(shot.up),
            shot.fov as f32,
            shot.width,
            shot.height,
        );
        for theme_name in &a.themes {
            let theme = match theme_name.as_str() {
                "dark" => Theme::Dark,
                "light" => Theme::Light,
                t => return Err(format!("no theme {t:?}")),
            };
            let studio = Studio {
                theme,
                center: f32x3(center),
                diagonal: diagonal as f32,
                units_per_metre: per_metre,
                exposure: 1.0,
            };
            let cam_az = (shot.eye[1] - center[1]).atan2(shot.eye[0] - center[0]);
            res.set_lights(ctx, &studio.lights(cam_az as f32));
            let n = (shot.width * shot.height) as usize;
            let (mut rgb, mut alpha) = (vec![0f64; n * 3], vec![0f64; n]);
            let (mut albedo, mut normal) = (vec![0f64; n * 3], vec![0f64; n * 3]);
            let (mut depth, mut lum2) = (vec![0f64; n], vec![0f64; n]);
            let mut alpha2 = vec![0f64; n];
            for s in 1..=a.samples {
                let mut state = GpuRenderState::new(s);
                state.enable_edges = 0;
                state.stylize = 0;
                state.max_depth = 8;
                studio.apply(&mut state);
                let film = pollster::block_on(
                    pipeline.render_resident_linear(ctx, &mut res, &camera, state),
                )
                .map_err(|e| e.to_string())?;
                for (acc, v) in rgb.iter_mut().zip(&film.rgb) {
                    *acc += *v as f64;
                }
                for (acc, v) in alpha.iter_mut().zip(&film.alpha) {
                    *acc += *v as f64;
                }
                for (acc, v) in albedo.iter_mut().zip(&film.albedo) {
                    *acc += *v as f64;
                }
                for (acc, v) in normal.iter_mut().zip(&film.normal) {
                    *acc += *v as f64;
                }
                for (i, acc) in depth.iter_mut().enumerate() {
                    *acc += film.depth[i] as f64;
                    let c = &film.rgb[i * 3..i * 3 + 3];
                    let l = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]) as f64;
                    lum2[i] += l * l;
                    alpha2[i] += (film.alpha[i] as f64).powi(2);
                }
            }
            let k = 1.0 / a.samples as f64;
            let mean = |v: &[f64]| v.iter().map(|x| (x * k) as f32).collect::<Vec<f32>>();
            let mut rgb = mean(&rgb);
            let mut alpha = mean(&alpha);
            if a.denoise != denoise::Mode::Off {
                let (albedo, depth) = (mean(&albedo), mean(&depth));
                // Unit normals from the summed ones; zero where nothing was hit.
                let normal: Vec<f32> = normal
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|c| {
                        let l = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
                        let s = if l > 1e-9 { 1.0 / l } else { 0.0 };
                        [c[0] * s, c[1] * s, c[2] * s].map(|v| v as f32)
                    })
                    .collect();
                // Variance of the mean's luminance: (E[l²] − E[l]²) / spp.
                let variance: Vec<f32> = (0..n)
                    .map(|i| {
                        let c = &rgb[i * 3..i * 3 + 3];
                        let m = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]) as f64;
                        ((lum2[i] * k - m * m).max(0.0) * k) as f32
                    })
                    .collect();
                let alpha_variance: Vec<f32> = (0..n)
                    .map(|i| {
                        let m = alpha[i] as f64;
                        ((alpha2[i] * k - m * m).max(0.0) * k) as f32
                    })
                    .collect();
                let used = denoise::run(
                    a.denoise,
                    denoise::Frame {
                        w: shot.width as usize,
                        h: shot.height as usize,
                        rgb: &mut rgb,
                        alpha: &mut alpha,
                        albedo: &albedo,
                        normal: &normal,
                        depth: &depth,
                        variance: &variance,
                        alpha_variance: &alpha_variance,
                    },
                )?;
                match used {
                    denoise::Used::Oidn(p) => println!("denoised: OIDN ({})", p.display()),
                    denoise::Used::Atrous => println!("denoised: à-trous"),
                }
            }
            let page = theme.page();
            let mut px16 = Vec::with_capacity(n * 6);
            let mut px8 = Vec::with_capacity(n * 3);
            for i in 0..n {
                let al = alpha[i].clamp(0.0, 1.0);
                // Straight colour of what covered the pixel, tone mapped once,
                // then over the page in sRGB, as the browser lays it.
                let c = if al > 1e-4 {
                    [0, 1, 2].map(|j| rgb[i * 3 + j].max(0.0) / al)
                } else {
                    [0.0; 3]
                };
                let t = Tone::Agx.apply(c);
                for j in 0..3 {
                    let o = encode_srgb(t[j].clamp(0.0, 1.0)) * al + page[j] * (1.0 - al);
                    px16.extend_from_slice(&((o * 65535.0).round() as u16).to_be_bytes());
                    px8.push((o * 255.0).round() as u8);
                }
            }
            let stem = a.out.join(format!("{name}-{theme_name}"));
            let png = stem.with_extension("png");
            write_png(&png, shot.width, shot.height, png::BitDepth::Sixteen, &px16)?;
            let tmp = a.out.join(format!(".{name}-{theme_name}.8.png"));
            write_png(&tmp, shot.width, shot.height, png::BitDepth::Eight, &px8)?;
            let webp = stem.with_extension("webp");
            let ok = Command::new("cwebp")
                .args(["-quiet", "-q", "88", "-m", "6"])
                .arg(&tmp)
                .arg("-o")
                .arg(&webp)
                .status()
                .map_err(|e| format!("cwebp: {e} (brew install webp)"))?;
            let _ = std::fs::remove_file(&tmp);
            if !ok.success() {
                return Err(format!("cwebp failed on {}", webp.display()));
            }
            println!(
                "RENDERED {name} {theme_name} {}x{} {} spp",
                shot.width, shot.height, a.samples
            );
            if let Some(dir) = &a.check {
                let approved = dir.join(format!("{name}-{theme_name}.png"));
                let v = look::compare(
                    &px8,
                    shot.width as usize,
                    shot.height as usize,
                    &approved,
                    a.limits,
                )?;
                println!(
                    "{} {name} {theme_name}: mean dE {:.2} (max {}), p99 {:.2} (max {})",
                    if v.pass { "LOOK OK" } else { "LOOK CHANGED" },
                    v.mean,
                    a.limits.mean,
                    v.p99,
                    a.limits.p99
                );
                failed |= !v.pass;
            }
        }
    }
    if failed {
        return Err(
            "the look changed (see LOOK CHANGED above); if it is meant to, approve the new stills"
                .into(),
        );
    }
    Ok(())
}

fn write_png(path: &Path, w: u32, h: u32, depth: png::BitDepth, data: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(depth);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(data).map_err(|e| e.to_string())
}
