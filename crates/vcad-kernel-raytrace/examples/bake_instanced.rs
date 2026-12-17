//! Pack triangle meshes as a rigid-instance scene and write its slabs: the
//! offline half of `packages/viewer` (see `packages/viewer/README.md`).
//!
//! ```text
//! cargo run --release -p vcad-kernel-raytrace --features gpu --example bake_instanced -- DIR
//! ```
//!
//! `DIR/parts.txt` lists the instances in order, one BLAS each:
//!
//! ```text
//! instance base
//! mesh base-0.tri 3
//! mesh base-1.tri 0
//! instance turret
//! mesh turret-0.tri 3
//! ```
//!
//! A `.tri` file is a triangle soup, little-endian `f32`: per triangle nine
//! position floats (three corners) then nine normal floats (one shading
//! normal per corner). The number after it is the material index every
//! triangle of that mesh gets, into a table the caller owns — this tool
//! never sees a material.
//!
//! Written back into `DIR`:
//!
//! * `nodes.bin` — the BVH-node slab, instance records first (48 B each)
//! * `triangles.bin` — the mesh-triangle slab (64 B each)
//! * `layout.txt` — per instance, in order: its BLAS root, its node range,
//!   its triangle range and its rest-frame bounds
//!
//! Instances are packed back to back in the order listed, so the tail of
//! both slabs is exactly the last instances': a loader can ship those as
//! separate chunks and write them into place later.

use std::collections::HashMap;
use std::fmt::Write as _;

use vcad_kernel_raytrace::gpu::{GpuGeometry, GpuMaterial, GpuScene, INSTANCE_SLAB};
use vcad_kernel_raytrace::{BrepBvh, Bvh};
use vcad_kernel_tessellate::TriangleMesh;

struct Part {
    name: String,
    /// (soup, material index)
    meshes: Vec<(Vec<f32>, u32)>,
}

fn read_parts(dir: &str) -> Vec<Part> {
    let text = std::fs::read_to_string(format!("{dir}/parts.txt")).expect("parts.txt");
    let mut parts: Vec<Part> = Vec::new();
    for line in text.lines() {
        let mut w = line.split_whitespace();
        match w.next() {
            Some("instance") => parts.push(Part {
                name: w.next().expect("instance name").to_string(),
                meshes: Vec::new(),
            }),
            Some("mesh") => {
                let file = w.next().expect("mesh file");
                let material: u32 = w.next().expect("material index").parse().expect("index");
                let bytes = std::fs::read(format!("{dir}/{file}")).expect(file);
                assert_eq!(bytes.len() % 72, 0, "{file}: not 18 f32 per triangle");
                let soup: Vec<f32> = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();
                parts
                    .last_mut()
                    .expect("mesh before any instance")
                    .meshes
                    .push((soup, material));
            }
            None => {}
            Some(other) => panic!("parts.txt: unknown line `{other}`"),
        }
    }
    parts
}

/// The exact bits of a triangle's nine position floats: how a packed
/// triangle (the BVH build reorders them) finds its material again.
fn key(p: &[f32]) -> [u32; 9] {
    std::array::from_fn(|i| p[i].to_bits())
}

/// One BLAS over `tris`, or, when the tree comes out deeper than the shader's
/// stack (long runs of slivers do it), two over its halves along the longest
/// axis, and so on. Each BLAS becomes its own instance on the same link.
fn pack(name: &str, mut tris: Vec<(&[f32], u32)>, out: &mut Vec<GpuScene>) {
    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut material_of: HashMap<[u32; 9], u32> = HashMap::new();
    for (tri, material) in &tris {
        vertices.extend_from_slice(&tri[..9]);
        normals.extend_from_slice(&tri[9..]);
        material_of.insert(key(&tri[..9]), *material);
    }
    let mesh = TriangleMesh {
        indices: (0..(vertices.len() / 3) as u32).collect(),
        vertices,
        normals,
        face_kinds: Vec::new(),
        face_ids: Vec::new(),
    };
    let bvh = Bvh::build_mesh(&mesh);
    match GpuScene::from_mesh_bvh_placed(&bvh, GpuMaterial::default(), None) {
        Ok(mut scene) => {
            for t in scene.triangles.iter_mut() {
                let mut k = [0u32; 9];
                for (i, v) in t.v0.iter().chain(&t.v1).chain(&t.v2).enumerate() {
                    k[i] = v.to_bits();
                }
                t.material_idx = *material_of
                    .get(&k)
                    .unwrap_or_else(|| panic!("instance {name}: a packed triangle moved"));
            }
            out.push(scene);
        }
        Err(e) => {
            assert!(tris.len() > 64, "instance {name}: {e}");
            let centre = |t: &[f32], a: usize| t[a] + t[3 + a] + t[6 + a];
            let axis = (0..3)
                .max_by(|&a, &b| {
                    let span = |a: usize| {
                        let (lo, hi) =
                            tris.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (t, _)| {
                                (lo.min(centre(t, a)), hi.max(centre(t, a)))
                            });
                        hi - lo
                    };
                    span(a).total_cmp(&span(b))
                })
                .unwrap();
            tris.sort_by(|a, b| centre(a.0, axis).total_cmp(&centre(b.0, axis)));
            let back = tris.split_off(tris.len() / 2);
            eprintln!("instance {name}: {e}; split in two");
            pack(name, tris, out);
            pack(name, back, out);
        }
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: bake_instanced DIR");
    let parts = read_parts(&dir);

    let mut packed = Vec::new();
    let mut names = Vec::new();
    for part in &parts {
        let tris: Vec<(&[f32], u32)> = part
            .meshes
            .iter()
            .flat_map(|(soup, m)| soup.as_chunks::<18>().0.iter().map(move |t| (&t[..], *m)))
            .collect();
        assert!(!tris.is_empty(), "instance {} has no triangles", part.name);
        let before = packed.len();
        pack(&part.name, tris, &mut packed);
        for k in 0..packed.len() - before {
            names.push(if k == 0 {
                part.name.clone()
            } else {
                format!("{}#{k}", part.name)
            });
        }
    }

    // `instanced` offsets each part's material indices by the materials of
    // the parts before it (one default each). The indices here are already
    // global, so take that back off.
    let counts: Vec<(usize, usize)> = packed
        .iter()
        .map(|p| (p.bvh_nodes.len(), p.triangles.len()))
        .collect();
    let mut scene = GpuScene::instanced(packed);
    let mut first_tri = 0usize;
    for (i, &(_, tris)) in counts.iter().enumerate() {
        for t in &mut scene.triangles[first_tri..first_tri + tris] {
            t.material_idx -= i as u32;
        }
        first_tri += tris;
    }
    scene
        .validate(None)
        .unwrap_or_else(|e| panic!("packed scene: {e}"));
    println!(
        "BVH depth {} (the shader's stack holds 64)",
        scene.bvh_depth()
    );

    let slabs = scene.slabs();
    std::fs::write(format!("{dir}/nodes.bin"), slabs[INSTANCE_SLAB].bytes).unwrap();
    std::fs::write(format!("{dir}/triangles.bin"), slabs[4].bytes).unwrap();

    let mut layout = String::new();
    let mut node = 1 + 2 * names.len();
    let mut tri = 0usize;
    for (name, &(nodes, tris)) in names.iter().zip(&counts) {
        let root = scene.bvh_nodes[node];
        writeln!(
            layout,
            "instance {} root {} nodes {} {} tris {} {} lo {} {} {} hi {} {} {}",
            name,
            node,
            node,
            nodes,
            tri,
            tris,
            root.aabb_min[0],
            root.aabb_min[1],
            root.aabb_min[2],
            root.aabb_max[0],
            root.aabb_max[1],
            root.aabb_max[2],
        )
        .unwrap();
        node += nodes;
        tri += tris;
    }
    std::fs::write(format!("{dir}/layout.txt"), &layout).unwrap();
    print!("{layout}");
    println!(
        "{} instances, {} triangles: nodes.bin {} bytes, triangles.bin {} bytes",
        parts.len(),
        tri,
        slabs[INSTANCE_SLAB].bytes.len(),
        slabs[4].bytes.len()
    );
}
