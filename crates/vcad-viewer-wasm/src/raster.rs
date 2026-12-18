//! The raster tier: the baked triangles drawn at the canvas's own resolution
//! while things move, so a drag is sharp and steady; the path tracer takes
//! over once they stop.
//!
//! It reads nothing the tracer owns. It keeps its own copy of the triangle
//! slab (the same 64-byte records, so a tool chunk is one more write) and of
//! the material table, takes each instance's pose from the rig every frame,
//! and is lit by the studio's own area lights and room fill. What it leaves
//! out is everything the tracer is for: bounce light, soft self-shadowing,
//! the bevel and grain finish. It is a stand-in that has to agree with the
//! tracer's frame on shape exactly and on tone closely, not a second look.
//!
//! Output is the tracer's: straight-alpha colour, AgX, display-encoded by
//! `pow(1/2.2)`, so the viewer's blit lays it over the page as it does a
//! traced frame. The 4x multisample resolve is premultiplied; the blit is
//! told so and divides it back out.

use kosm_render::gpu::{wgpu, GpuAreaLight, GpuMaterial};

/// The slot motion frames are drawn into, at the canvas's size.
pub const MOTION: usize = 0;
/// The slot drawn at the trace's size, for [`TRANSFER_WGSL`].
pub const LIGHT: usize = 1;

/// The most studio lights drawn.
pub const MAX_LIGHTS: usize = 4;
const SAMPLES: u32 = 4;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const UNIFORM_BYTES: u64 = 4 * (8 * 4 + 4 * 4 * MAX_LIGHTS as u64);

const WGSL: &str = r#"
struct Light { center: vec4<f32>, u: vec4<f32>, v: vec4<f32>, emission: vec4<f32> }
struct U {
    // xyz eye; w tan(fov/2).
    eye: vec4<f32>,
    // Camera basis; forward.w aspect, right.w near, up.w far.
    fwd: vec4<f32>,
    right: vec4<f32>,
    up: vec4<f32>,
    // rgb the room fill's radiance; w the light count.
    fill: vec4<f32>,
    // x the material base, y the instance count, z 1 when there is a
    // floor, w the bounce.
    misc: vec4<f32>,
    // x, y the radii the floor's shadow fades out between; z the half-width
    // of the square the shadow map covers; w the room fill's irradiance on
    // the floor (luminance).
    floor: vec4<f32>,
    pad: vec4<f32>,
    lights: array<Light, 4>,
}
struct Tri {
    v0: vec3<f32>, n0: u32,
    v1: vec3<f32>, n1: u32,
    v2: vec3<f32>, n2: u32,
    material: u32, instance: u32, flags: u32, pad: u32,
}
// Per instance: three rows of local -> world, then (visible, 0, 0, 0).
struct Pose { r0: vec4<f32>, r1: vec4<f32>, r2: vec4<f32>, flags: vec4<f32> }
struct Mat { color: vec4<f32>, params: vec4<f32> }

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> tris: array<Tri>;
@group(0) @binding(2) var<storage, read> poses: array<Pose>;
@group(0) @binding(3) var<storage, read> mats: array<Mat>;

struct V {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) @interpolate(flat) material: u32,
}

fn oct(bits: u32) -> vec3<f32> {
    let e = unpack2x16snorm(bits);
    var v = vec3<f32>(e, 1.0 - abs(e.x) - abs(e.y));
    let t = max(-v.z, 0.0);
    v.x += select(t, -t, v.x >= 0.0);
    v.y += select(t, -t, v.y >= 0.0);
    return normalize(v);
}

fn clip_of(w: vec3<f32>) -> vec4<f32> {
    let p = w - u.eye.xyz;
    let z = dot(p, u.fwd.xyz);
    let near = u.right.w;
    let far = u.up.w;
    return vec4<f32>(
        dot(p, u.right.xyz) / (u.eye.w * u.fwd.w),
        dot(p, u.up.xyz) / u.eye.w,
        far * (z - near) / (far - near),
        z,
    );
}

struct Corner { ok: bool, world: vec3<f32>, normal: vec3<f32>, material: u32 }

// Triangle corner `vi` in the world, or not ok for a hidden instance or an
// unused slot of the slab's spare room (two corners equal).
fn corner(vi: u32) -> Corner {
    var c: Corner;
    c.ok = false;
    let t = tris[vi / 3u];
    let k = vi % 3u;
    if t.instance >= u32(u.misc.y) || all(t.v0 == t.v1) { return c; }
    let pose = poses[t.instance];
    if pose.flags.x < 0.5 { return c; }
    var lp = t.v0;
    var nb = t.n0;
    if k == 1u { lp = t.v1; nb = t.n1; }
    if k == 2u { lp = t.v2; nb = t.n2; }
    var n = normalize(cross(t.v1 - t.v0, t.v2 - t.v0));
    if (t.flags & 1u) != 0u { n = oct(nb); }
    let h = vec4<f32>(lp, 1.0);
    c.world = vec3<f32>(dot(pose.r0, h), dot(pose.r1, h), dot(pose.r2, h));
    c.normal = vec3<f32>(dot(pose.r0.xyz, n), dot(pose.r1.xyz, n), dot(pose.r2.xyz, n));
    c.material = u32(u.misc.x) + t.material;
    c.ok = true;
    return c;
}

@vertex fn vs(@builtin(vertex_index) vi: u32) -> V {
    var o: V;
    o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    let c = corner(vi);
    if !c.ok { return o; }
    o.pos = clip_of(c.world);
    o.world = c.world;
    o.normal = c.normal;
    o.material = c.material;
    return o;
}

// The shadow map: the product flattened onto the floor (z = 0) from each
// light's centre, light k into channel k, over the square of half-width
// floor.z. Blurred afterwards into the penumbra an area light casts.
struct S { @builtin(position) pos: vec4<f32>, @location(0) @interpolate(flat) k: u32 }

@vertex fn vs_shadow(@builtin(vertex_index) vi: u32, @builtin(instance_index) k: u32) -> S {
    var o: S;
    o.k = k;
    o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    let c = corner(vi);
    if !c.ok { return o; }
    let lc = u.lights[k].center.xyz;
    let w = vec3<f32>(c.world.xy, max(c.world.z, 0.0));
    let h = lc.z - w.z;
    if h <= 1e-4 { return o; }
    let p = lc + (w - lc) * (lc.z / h);
    o.pos = vec4<f32>(p.xy / u.floor.z, 0.5, 1.0);
    return o;
}

@fragment fn fs_shadow(s: S) -> @location(0) vec4<f32> {
    var m = vec4<f32>(0.0);
    m[s.k] = 1.0;
    return m;
}

@group(1) @binding(0) var occ: texture_2d<f32>;
@group(1) @binding(1) var occ_smp: sampler;

struct F { @builtin(position) pos: vec4<f32>, @location(0) world: vec3<f32> }

@vertex fn vs_floor(@builtin(vertex_index) vi: u32) -> F {
    var q = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    var o: F;
    o.world = vec3<f32>(q[vi] * u.floor.z, 0.0);
    o.pos = clip_of(o.world);
    return o;
}

// The catcher floor, as the tracer's: black, covered by the share of the
// light reaching it that the product blocks.
@fragment fn fs_floor(f: F) -> @location(0) vec4<f32> {
    let fade = 1.0 - smoothstep(u.floor.x, u.floor.y, length(f.world.xy));
    if fade <= 0.0 { discard; }
    let uv = vec2<f32>(0.5 + 0.5 * f.world.x / u.floor.z, 0.5 - 0.5 * f.world.y / u.floor.z);
    let o = textureSampleLevel(occ, occ_smp, uv, 0.0);
    let lum = vec3<f32>(0.2126, 0.7152, 0.0722);
    var open = u.floor.w;
    // The sky is shut out about as much as the lights are, on average.
    var lit = u.floor.w * (1.0 - 0.25 * (o.x + o.y + o.z + o.w));
    let count = u32(u.fill.w);
    for (var k = 0u; k < count; k++) {
        let L = u.lights[k];
        let d = L.center.xyz - f.world;
        let dist2 = max(dot(d, d), 1e-6);
        let wi = d / sqrt(dist2);
        let ln = normalize(cross(L.u.xyz, L.v.xyz));
        let area = 4.0 * length(cross(L.u.xyz, L.v.xyz));
        if wi.z <= 0.0 { continue; }
        let e = dot(L.emission.rgb, lum) * wi.z * abs(dot(wi, ln)) * area / dist2;
        open += e;
        lit += e * (1.0 - o[k]);
    }
    if open <= 0.0 { discard; }
    return vec4<f32>(0.0, 0.0, 0.0, clamp(1.0 - lit / open, 0.0, 1.0) * fade);
}

const PI: f32 = 3.14159265;

fn agx(x: vec3<f32>) -> vec3<f32> {
    let inset = mat3x3<f32>(
        vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
        vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
        vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104),
    );
    let outset = mat3x3<f32>(
        vec3<f32>(1.19687900512017, -0.0528968517574562, -0.0529716355144438),
        vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
        vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116),
    );
    let min_ev = -12.47393;
    let max_ev = 4.026069;
    var v = inset * max(x, vec3<f32>(1e-10));
    v = clamp(log2(v), vec3<f32>(min_ev), vec3<f32>(max_ev));
    v = (v - min_ev) / (max_ev - min_ev);
    let v2 = v * v;
    let v4 = v2 * v2;
    v = 15.5 * v4 * v2 - 40.14 * v4 * v + 31.96 * v4 - 6.868 * v2 * v + 0.4298 * v2 + 0.1191 * v - 0.00232;
    v = outset * v;
    return clamp(pow(max(v, vec3<f32>(0.0)), vec3<f32>(2.2)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn ggx_d(nh: f32, a: f32) -> f32 {
    let a2 = a * a;
    let d = nh * nh * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

fn smith(nv: f32, nl: f32, a: f32) -> f32 {
    let k = a * 0.5;
    return (nv / (nv * (1.0 - k) + k)) * (nl / (nl * (1.0 - k) + k));
}

@fragment fn fs(i: V) -> @location(0) vec4<f32> {
    let m = mats[i.material];
    let albedo = m.color.rgb;
    let metallic = m.params.x;
    let rough = clamp(m.params.y, 0.04, 1.0);
    let v = normalize(u.eye.xyz - i.world);
    var n = normalize(i.normal);
    if dot(n, v) < 0.0 { n = -n; }
    let nv = max(dot(n, v), 1e-3);
    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let diffuse = albedo * (1.0 - metallic);
    var c = vec3<f32>(0.0);
    var surround = vec3<f32>(0.0);
    let count = u32(u.fill.w);
    for (var k = 0u; k < count; k++) {
        let L = u.lights[k];
        let d = L.center.xyz - i.world;
        let dist2 = max(dot(d, d), 1e-6);
        let dist = sqrt(dist2);
        let l = d / dist;
        let nl = dot(n, l);
        let ln = normalize(cross(L.u.xyz, L.v.xyz));
        let area = 4.0 * length(cross(L.u.xyz, L.v.xyz));
        let cos_l = abs(dot(ln, l));
        surround += L.emission.rgb * area * cos_l / dist2;
        if nl <= 0.0 { continue; }
        // Irradiance from the panel, as a point at its centre.
        let e = L.emission.rgb * area * cos_l / dist2 * nl;
        // The panel's size widens the highlight (Karis' sphere-light trick).
        let size = sqrt(area) * 0.5;
        let a = clamp(rough * rough + size / (2.0 * dist), 0.0, 1.0);
        let a0 = rough * rough;
        let norm = (a0 / a) * (a0 / a);
        let h = normalize(l + v);
        let fh = f0 + (1.0 - f0) * pow(1.0 - max(dot(h, v), 0.0), 5.0);
        let spec = ggx_d(max(dot(n, h), 0.0), a) * smith(nv, nl, a) / (4.0 * nv * nl) * norm;
        c += e * (diffuse / PI * (1.0 - fh) + fh * spec);
    }
    // What the tracer gets from bounces: the light the panels put on the
    // scene, returned from all around, plus the room fill.
    let around = u.fill.rgb + u.misc.w * surround / PI;
    let fe = f0 + (1.0 - f0) * pow(1.0 - nv, 5.0) * (1.0 - rough);
    c += around * (diffuse * (1.0 - fe) + fe);
    return vec4<f32>(pow(agx(c), vec3<f32>(1.0 / 2.2)), 1.0);
}
"#;

const BLUR_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
// xy one tap's step in uv.
@group(0) @binding(2) var<uniform> step: vec4<f32>;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: V;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var i = -6; i <= 6; i++) {
        let x = f32(i) / 3.0;
        let w = exp(-0.5 * x * x);
        acc += w * textureSampleLevel(src, smp, v.uv + step.xy * f32(i), 0.0);
        wsum += w;
    }
    return acc / wsum;
}
"#;

/// The shadow map's size, texels a side.
const SHADOW_SIZE: u32 = 512;
const SHADOW: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// One frame's worth of what the raster pass draws from.
pub struct Frame<'a> {
    /// Camera position, look-at point and vertical field of view (radians).
    pub eye: [f32; 3],
    /// See `eye`.
    pub look_at: [f32; 3],
    /// See `eye`.
    pub fov: f32,
    /// Each instance's local -> world rows and whether it is shown.
    pub poses: &'a [([[f32; 4]; 3], bool)],
    /// Added to every triangle's material index (the colourway).
    pub material_base: u32,
    /// The studio's area lights.
    pub lights: &'a [GpuAreaLight],
    /// The room fill's radiance.
    pub fill: [f32; 3],
    /// How much of the panels' light comes back as bounce.
    pub bounce: f32,
    /// The catcher floor's shadow fade radii, if there is a floor.
    pub floor: Option<(f32, f32)>,
    /// The shadow's blur, a fraction of the fade's outer radius.
    pub softness: f32,
}

struct Targets {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
}

/// The raster pass; see the module docs.
pub struct Raster {
    pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
    floor_pipeline: wgpu::RenderPipeline,
    blur_pipeline: wgpu::RenderPipeline,
    blur_layout: wgpu::BindGroupLayout,
    floor_layout: wgpu::BindGroupLayout,
    blur_steps: [wgpu::Buffer; 2],
    sampler: wgpu::Sampler,
    shadow: [wgpu::TextureView; 2],
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    tris: Option<wgpu::Buffer>,
    tri_count: u32,
    mats: Option<wgpu::Buffer>,
    poses: Option<wgpu::Buffer>,
    /// Per slot: [`MOTION`] at the canvas's size, [`LIGHT`] at the trace's.
    targets: [Option<Targets>; 2],
}

impl Raster {
    /// Build the pipeline.
    pub fn new(device: &wgpu::Device) -> Self {
        let entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let ro = wgpu::BufferBindingType::Storage { read_only: true };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewer raster"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, ro),
                entry(2, ro),
                entry(3, ro),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer raster"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let floor_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewer raster floor"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewer raster blur"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let blur_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer raster blur"),
            source: wgpu::ShaderSource::Wgsl(BLUR_WGSL.into()),
        });
        let pipeline_layout = |groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<Option<&wgpu::BindGroupLayout>> =
                groups.iter().map(|g| Some(*g)).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("viewer raster"),
                bind_group_layouts: &groups,
                ..Default::default()
            })
        };
        let depth = |write: bool| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(write),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        };
        let msaa = wgpu::MultisampleState {
            count: SAMPLES,
            ..Default::default()
        };
        let pipe = |module: &wgpu::ShaderModule,
                    layout: &wgpu::PipelineLayout,
                    vs: &str,
                    fs: &str,
                    target: wgpu::ColorTargetState,
                    depth: Option<wgpu::DepthStencilState>,
                    multisample: wgpu::MultisampleState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("viewer raster"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vs),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs),
                    targets: &[Some(target)],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: depth,
                multisample,
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = pipe(
            &module,
            &pipeline_layout(&[&layout]),
            "vs",
            "fs",
            COLOR.into(),
            Some(depth(true)),
            msaa,
        );
        let floor_pipeline = pipe(
            &module,
            &pipeline_layout(&[&layout, &floor_layout]),
            "vs_floor",
            "fs_floor",
            COLOR.into(),
            Some(depth(false)),
            msaa,
        );
        let max = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Max,
        };
        let shadow_pipeline = pipe(
            &module,
            &pipeline_layout(&[&layout]),
            "vs_shadow",
            "fs_shadow",
            wgpu::ColorTargetState {
                format: SHADOW,
                blend: Some(wgpu::BlendState {
                    color: max,
                    alpha: max,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            },
            None,
            Default::default(),
        );
        let blur_pipeline = pipe(
            &blur_module,
            &pipeline_layout(&[&blur_layout]),
            "vs",
            "fs",
            SHADOW.into(),
            None,
            Default::default(),
        );
        let shadow_tex = || {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("viewer raster shadow"),
                    size: wgpu::Extent3d {
                        width: SHADOW_SIZE,
                        height: SHADOW_SIZE,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: SHADOW,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let step = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("viewer raster blur"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("viewer raster shadow"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewer raster"),
            size: UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Raster {
            pipeline,
            shadow_pipeline,
            floor_pipeline,
            blur_pipeline,
            blur_layout,
            floor_layout,
            blur_steps: [step(), step()],
            sampler,
            shadow: [shadow_tex(), shadow_tex()],
            layout,
            uniform,
            tris: None,
            tri_count: 0,
            mats: None,
            poses: None,
            targets: [None, None],
        }
    }

    /// Take a scene's triangle slab (at its full allocated size) and
    /// material table.
    pub fn set_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        triangles: &[u8],
        materials: &[GpuMaterial],
    ) {
        let tris = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewer raster triangles"),
            size: triangles.len().max(64) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&tris, 0, triangles);
        self.tri_count = (triangles.len() / crate::rig::TRIANGLE_BYTES) as u32;
        self.tris = Some(tris);
        let flat: Vec<[f32; 8]> = materials
            .iter()
            .map(|m| {
                [
                    m.color[0],
                    m.color[1],
                    m.color[2],
                    1.0,
                    m.metallic,
                    m.roughness,
                    m.clearcoat,
                    m.clearcoat_roughness,
                ]
            })
            .collect();
        let mats = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewer raster materials"),
            size: (flat.len().max(1) * 32) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&mats, 0, bytemuck::cast_slice(&flat));
        self.mats = Some(mats);
    }

    /// The size of the last frame drawn into `slot`, if any.
    pub fn size(&self, slot: usize) -> Option<(u32, u32)> {
        self.targets[slot].as_ref().map(|t| t.size)
    }

    /// The last frame drawn into `slot` (premultiplied), if any.
    pub fn last(&self, slot: usize) -> Option<&wgpu::TextureView> {
        self.targets[slot].as_ref().map(|t| &t.resolve)
    }

    /// Overwrite part of the triangle slab: a tool chunk landing.
    pub fn write_triangles(&self, queue: &wgpu::Queue, offset: u64, bytes: &[u8]) {
        if let Some(t) = &self.tris {
            queue.write_buffer(t, offset, bytes);
        }
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, slot: usize, size: (u32, u32)) {
        if self.targets[slot].as_ref().is_none_or(|t| t.size != size) {
            let tex = |label, format, samples, usage| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: size.0,
                            height: size.1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: samples,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            let attach = wgpu::TextureUsages::RENDER_ATTACHMENT;
            self.targets[slot] = Some(Targets {
                size,
                msaa: tex("viewer raster msaa", COLOR, SAMPLES, attach),
                depth: tex("viewer raster depth", DEPTH, SAMPLES, attach),
                resolve: tex(
                    "viewer raster resolve",
                    COLOR,
                    1,
                    attach | wgpu::TextureUsages::TEXTURE_BINDING,
                ),
            });
        }
    }

    /// Draw a frame at `size` into `slot` and return the resolved picture
    /// (premultiplied), or `None` before a scene is set.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot: usize,
        size: (u32, u32),
        frame: &Frame,
    ) -> Option<&wgpu::TextureView> {
        if self.tris.is_none() || self.mats.is_none() {
            return None;
        }
        self.ensure_targets(device, slot, size);
        let (tris, mats) = (self.tris.as_ref()?, self.mats.as_ref()?);
        // Poses.
        let rows: Vec<[f32; 4]> = frame
            .poses
            .iter()
            .flat_map(|(r, shown)| [r[0], r[1], r[2], [*shown as u32 as f32, 0.0, 0.0, 0.0]])
            .collect();
        let bytes = (rows.len().max(1) * 16) as u64;
        if self.poses.as_ref().is_none_or(|b| b.size() < bytes) {
            self.poses = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("viewer raster poses"),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let poses = self.poses.as_ref().expect("just made");
        queue.write_buffer(poses, 0, bytemuck::cast_slice(&rows));

        // Camera, as the tracer derives it.
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let cross = |a: [f32; 3], b: [f32; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let unit = |a: [f32; 3]| {
            let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-12);
            [a[0] / l, a[1] / l, a[2] / l]
        };
        let d = sub(frame.look_at, frame.eye);
        let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
        let f = unit(d);
        let r = unit(cross(f, [0.0, 0.0, 1.0]));
        let up = cross(r, f);
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let (near, far) = (dist * 0.01, dist * 100.0);
        let mut u = vec![0f32; (UNIFORM_BYTES / 4) as usize];
        let e = frame.eye;
        u[..16].copy_from_slice(&[
            e[0],
            e[1],
            e[2],
            (frame.fov * 0.5).tan(),
            f[0],
            f[1],
            f[2],
            aspect,
            r[0],
            r[1],
            r[2],
            near,
            up[0],
            up[1],
            up[2],
            far,
        ]);
        let n = frame.lights.len().min(MAX_LIGHTS);
        u[16..20].copy_from_slice(&[frame.fill[0], frame.fill[1], frame.fill[2], n as f32]);
        u[20..24].copy_from_slice(&[
            frame.material_base as f32,
            frame.poses.len() as f32,
            frame.floor.is_some() as u32 as f32,
            frame.bounce,
        ]);
        let (r0, r1) = frame.floor.unwrap_or((0.0, 1.0));
        let fill_lum = 0.2126 * frame.fill[0] + 0.7152 * frame.fill[1] + 0.0722 * frame.fill[2];
        u[24..28].copy_from_slice(&[r0, r1, r1, std::f32::consts::PI * fill_lum]);
        for (k, l) in frame.lights.iter().take(n).enumerate() {
            let at = 32 + 16 * k;
            u[at..at + 4].copy_from_slice(&l.center);
            u[at + 4..at + 8].copy_from_slice(&l.u);
            u[at + 8..at + 12].copy_from_slice(&l.v);
            u[at + 12..at + 16].copy_from_slice(&l.emission);
        }
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&u));

        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewer raster"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: tris.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: poses.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: mats.as_entire_binding(),
                },
            ],
        });
        let count = self.tri_count;
        let t = self.targets[slot].as_ref()?;
        let mut encoder = device.create_command_encoder(&Default::default());
        let floor_group = if frame.floor.is_some() {
            // The product flattened onto the floor from each light...
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("viewer raster shadow"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.shadow[0],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.shadow_pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.draw(0..count * 3, 0..n as u32);
            }
            // ...then softened across and down, into the penumbra.
            let blur = frame.softness * 0.5 / 4.0;
            queue.write_buffer(
                &self.blur_steps[0],
                0,
                bytemuck::cast_slice(&[blur, 0.0, 0.0, 0.0]),
            );
            queue.write_buffer(
                &self.blur_steps[1],
                0,
                bytemuck::cast_slice(&[0.0, blur, 0.0, 0.0]),
            );
            for (k, (from, to)) in [(0, 1), (1, 0)].into_iter().enumerate() {
                let g = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("viewer raster blur"),
                    layout: &self.blur_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&self.shadow[from]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: self.blur_steps[k].as_entire_binding(),
                        },
                    ],
                });
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("viewer raster blur"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.shadow[to],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.blur_pipeline);
                pass.set_bind_group(0, &g, &[]);
                pass.draw(0..3, 0..1);
            }
            Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("viewer raster floor"),
                layout: &self.floor_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.shadow[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            }))
        } else {
            None
        };
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewer raster"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.msaa,
                    depth_slice: None,
                    resolve_target: Some(&t.resolve),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &group, &[]);
            if let Some(fg) = &floor_group {
                pass.set_pipeline(&self.floor_pipeline);
                pass.set_bind_group(1, fg, &[]);
                pass.draw(0..6, 0..1);
            }
            pass.set_pipeline(&self.pipeline);
            pass.draw(0..count * 3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
        Some(&t.resolve)
    }
}

/// The traced light laid onto a sharp raster frame: a trace at a fraction
/// of the canvas's size converges several times sooner than one at full
/// size, and what it adds to the raster frame (shadows, bounce, the bevel's
/// sheen) is mostly smooth. So the difference between the trace and a
/// raster frame drawn at the trace's own size is upsampled onto the raster
/// frame at the canvas's size, each of the four nearest trace texels
/// weighted by how much its raster texel looks like the sharp raster pixel,
/// which keeps one part's light off its neighbour across an edge.
pub const TRANSFER_WGSL: &str = r#"
@group(0) @binding(0) var traced: texture_2d<f32>;
@group(0) @binding(1) var low: texture_2d<f32>;
@group(0) @binding(2) var full: texture_2d<f32>;
// x how much of the difference to add (the trace's share), y the guide's
// tolerance.
@group(0) @binding(3) var<uniform> t: vec4<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    let r = textureLoad(full, p, 0);
    let fsz = vec2<f32>(textureDimensions(full));
    let lsz = vec2<i32>(textureDimensions(low));
    let x = pos.xy * vec2<f32>(lsz) / fsz - 0.5;
    let i0 = vec2<i32>(floor(x));
    let f = fract(x);
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<i32>(j % 2, j / 2);
        let q = clamp(i0 + o, vec2<i32>(0), lsz - 1);
        let tr = textureLoad(traced, q, 0);
        let tp = vec4<f32>(tr.rgb * tr.a, tr.a);
        let l = textureLoad(low, q, 0);
        let bw = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
        let d = r - l;
        let w = bw * (exp(-dot(d, d) / (t.y * t.y)) + 1e-4);
        acc += w * (tp - l);
        wsum += w;
    }
    let lit = clamp(r + acc / max(wsum, 1e-8), vec4<f32>(0.0), vec4<f32>(1.0));
    let o = mix(r, lit, t.x);
    return vec4<f32>(min(o.rgb, vec3<f32>(o.a)), o.a);
}
"#;

const UNDER: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The pass [`TRANSFER_WGSL`] runs in, and the picture it leaves.
pub struct Transfer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    out: Option<((u32, u32), wgpu::TextureView)>,
}

impl Transfer {
    /// Build the pipeline.
    pub fn new(device: &wgpu::Device) -> Self {
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewer transfer"),
            entries: &[
                tex(0),
                tex(1),
                tex(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer transfer"),
            source: wgpu::ShaderSource::Wgsl(TRANSFER_WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("viewer transfer"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("viewer transfer"),
                    bind_group_layouts: &[Some(&layout)],
                    ..Default::default()
                }),
            ),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(UNDER.into())],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewer transfer"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Transfer {
            pipeline,
            layout,
            params,
            out: None,
        }
    }

    /// The last picture made (premultiplied), if any.
    pub fn last(&self) -> Option<&wgpu::TextureView> {
        self.out.as_ref().map(|(_, v)| v)
    }

    /// Lay `traced` (straight alpha, the trace's size) onto `full` (the
    /// raster frame at `size`, premultiplied) through `low` (a raster frame
    /// at the trace's size), adding `share` of the difference.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        traced: &wgpu::TextureView,
        low: &wgpu::TextureView,
        full: &wgpu::TextureView,
        size: (u32, u32),
        share: f32,
        tolerance: f32,
    ) -> &wgpu::TextureView {
        if self.out.as_ref().is_none_or(|(s, _)| *s != size) {
            let view = device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("viewer transfer"),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: UNDER,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            self.out = Some((size, view));
        }
        queue.write_buffer(
            &self.params,
            0,
            bytemuck::cast_slice(&[share, tolerance, 0.0, 0.0]),
        );
        let entry = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewer transfer"),
            layout: &self.layout,
            entries: &[
                entry(0, traced),
                entry(1, low),
                entry(2, full),
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.params.as_entire_binding(),
                },
            ],
        });
        let out = &self.out.as_ref().expect("just made").1;
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewer transfer"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
        out
    }
}
