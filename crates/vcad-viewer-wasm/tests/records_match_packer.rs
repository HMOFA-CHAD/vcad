//! This crate writes the instance records the packer in vcad-kernel-raytrace
//! defines, without linking it. These tests are what keeps the two writers
//! in step: the same scene, posed both ways, must give the same bytes.

use vcad_kernel_math::{Dir3, Transform, Vec3};
use vcad_kernel_raytrace::gpu::{GpuBvhNode, GpuMaterial, GpuScene};
use vcad_kernel_raytrace::{BrepBvh, Bvh};
use vcad_kernel_tessellate::TriangleMesh;
use vcad_viewer_wasm::rig::{Rig, NODE_BYTES, NODE_INSTANCED, TRIANGLE_BYTES};

/// A box as twelve triangles, unindexed.
fn box_mesh(lo: [f32; 3], hi: [f32; 3]) -> TriangleMesh {
    let c = |i: usize| {
        [
            if i & 1 == 0 { lo[0] } else { hi[0] },
            if i & 2 == 0 { lo[1] } else { hi[1] },
            if i & 4 == 0 { lo[2] } else { hi[2] },
        ]
    };
    let quads = [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ];
    let mut vertices = Vec::new();
    for q in quads {
        for i in [0, 1, 2, 0, 2, 3] {
            vertices.extend_from_slice(&c(q[i]));
        }
    }
    TriangleMesh {
        indices: (0..(vertices.len() / 3) as u32).collect(),
        vertices,
        normals: Vec::new(),
        face_kinds: Vec::new(),
        face_ids: Vec::new(),
    }
}

fn part(lo: [f32; 3], hi: [f32; 3]) -> GpuScene {
    let bvh = Bvh::build_mesh(&box_mesh(lo, hi));
    GpuScene::from_mesh_bvh_placed(&bvh, GpuMaterial::default(), None).unwrap()
}

/// Three boxes: a base, an arm on a skewed joint, a forearm on the arm.
fn scene() -> GpuScene {
    GpuScene::instanced(vec![
        part([-40.0, -40.0, 0.0], [40.0, 40.0, 60.0]),
        part([0.0, -15.0, 60.0], [220.0, 15.0, 90.0]),
        part([220.0, -10.0, 65.0], [400.0, 10.0, 85.0]),
    ])
}

const AXES: [[f64; 3]; 3] = [[0.0, 0.0, 1.0], [0.3, 1.0, 0.2], [0.0, 1.0, 0.0]];
const ORIGINS: [[f64; 3]; 3] = [[0.0, 0.0, 0.0], [0.0, 0.0, 75.0], [220.0, 0.0, 75.0]];

fn rig_for(scene: &GpuScene) -> Rig {
    let mut links = Vec::new();
    let mut instances = Vec::new();
    for i in 0..3 {
        links.extend_from_slice(&[
            i as f32 - 1.0,
            AXES[i][0] as f32,
            AXES[i][1] as f32,
            AXES[i][2] as f32,
            ORIGINS[i][0] as f32,
            ORIGINS[i][1] as f32,
            ORIGINS[i][2] as f32,
            -10.0,
            10.0,
        ]);
        let root = scene.bvh_nodes[1 + 2 * i].left_or_first;
        let blas = scene.bvh_nodes[root as usize];
        instances.extend_from_slice(&[i as f32, root as f32]);
        instances.extend_from_slice(&blas.aabb_min[..3]);
        instances.extend_from_slice(&blas.aabb_max[..3]);
        instances.push(1.0);
    }
    Rig::from_flat(&links, &instances).unwrap()
}

/// The packer's own FK, as `examples/arm_bench.rs` does it.
fn pose_with_the_packer(scene: &mut GpuScene, q: [f64; 3]) {
    let mut world: Vec<Transform> = Vec::new();
    for i in 0..3 {
        let [ox, oy, oz] = ORIGINS[i];
        // The axis as the rig sees it: through f32, like everything a loader hands over.
        let a = AXES[i].map(|v| v as f32 as f64);
        let axis = Dir3::new_normalize(Vec3::new(a[0], a[1], a[2]));
        let local = Transform::translation(ox, oy, oz)
            .then(&Transform::rotation_about_axis(&axis, q[i]))
            .then(&Transform::translation(-ox, -oy, -oz));
        world.push(if i == 0 {
            local
        } else {
            world[i - 1].then(&local)
        });
    }
    for (i, t) in world.iter().enumerate() {
        scene.set_instance_transform(i, t);
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-3 + 1e-5 * a.abs().max(b.abs())
}

#[test]
fn the_record_sizes_are_the_packers() {
    assert_eq!(NODE_BYTES, std::mem::size_of::<GpuBvhNode>());
    assert_eq!(
        TRIANGLE_BYTES,
        std::mem::size_of::<vcad_kernel_raytrace::gpu::GpuTriangle>()
    );
    assert_eq!(NODE_INSTANCED, vcad_kernel_raytrace::gpu::NODE_INSTANCED);
    assert_eq!(
        vcad_viewer_wasm::rig::NODES_SLAB,
        vcad_kernel_raytrace::gpu::INSTANCE_SLAB
    );
}

#[test]
fn rest_pose_records_are_byte_identical() {
    let scene = scene();
    assert_eq!(rig_for(&scene).records(), scene.instance_records());
}

#[test]
fn posed_records_match_the_packer() {
    for q in [[0.4, -0.9, 1.3], [-2.0, 0.25, -0.6], [3.0, 1.5, 0.0]] {
        let mut scene = scene();
        pose_with_the_packer(&mut scene, q);
        let mut rig = rig_for(&scene);
        for (i, a) in q.iter().enumerate() {
            rig.set_angle(i, *a);
        }
        let ours = rig.records();
        let theirs = scene.instance_records();
        assert_eq!(ours.len(), theirs.len());
        let ours: &[GpuBvhNode] = bytemuck::cast_slice(&ours);
        let theirs: &[GpuBvhNode] = bytemuck::cast_slice(theirs);
        for (k, (a, b)) in ours.iter().zip(theirs).enumerate() {
            for c in 0..4 {
                assert!(
                    close(a.aabb_min[c], b.aabb_min[c]),
                    "node {k} min {c}: {a:?} vs {b:?}"
                );
                assert!(
                    close(a.aabb_max[c], b.aabb_max[c]),
                    "node {k} max {c}: {a:?} vs {b:?}"
                );
            }
            if k == 0 || k % 2 == 1 {
                // Header and bounds records: plain integers.
                assert_eq!(
                    (a.left_or_first, a.right_or_count, a.is_leaf),
                    (b.left_or_first, b.right_or_count, b.is_leaf),
                    "node {k}"
                );
            } else {
                // Matrix records: the third row, bit-cast.
                for (x, y) in [
                    (a.left_or_first, b.left_or_first),
                    (a.right_or_count, b.right_or_count),
                    (a.is_leaf, b.is_leaf),
                    (a._pad, b._pad),
                ] {
                    assert!(
                        close(f32::from_bits(x), f32::from_bits(y)),
                        "node {k}: {a:?} vs {b:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_material_base_matches_the_packer() {
    let mut scene = scene();
    scene.set_material_base(9);
    let mut rig = rig_for(&scene);
    rig.set_material_base(9);
    assert_eq!(rig.records(), scene.instance_records());
}
