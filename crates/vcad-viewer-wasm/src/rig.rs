//! The jointed scene on the CPU: forward kinematics and the instance records
//! the shader reads.
//!
//! A baked scene is one BLAS per rigid part, each in its own rest-pose frame,
//! behind a table of instance records at the front of the BVH-node slab (the
//! layout is `vcad_kernel_raytrace::gpu::instanced`'s; this module is the
//! second writer of it, because that crate links the kernel and this one must
//! not). Posing the scene rewrites those records and nothing else:
//! `(1 + 2n) * 48` bytes.
//!
//! Units are whatever the bake used (millimetres). Angles are radians.

/// Size of one BVH node, and so of one instance record.
pub const NODE_BYTES: usize = 48;

/// `is_leaf` of node 0 in an instanced scene.
pub const NODE_INSTANCED: u32 = 2;

/// Which geometry slab carries the BVH nodes (and the instance records).
pub const NODES_SLAB: usize = 2;

/// Which geometry slab carries the mesh triangles.
pub const TRIANGLES_SLAB: usize = 4;

/// Size of one packed mesh triangle.
pub const TRIANGLE_BYTES: usize = 64;

/// A link nobody is parented to: the instance sits still in the world.
pub const WORLD: u32 = u32::MAX;

/// A rigid motion, `p -> r * p + t`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rigid {
    /// Rotation, row-major.
    pub r: [[f64; 3]; 3],
    /// Translation.
    pub t: [f64; 3],
}

impl Rigid {
    /// The identity.
    pub const IDENTITY: Rigid = Rigid {
        r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        t: [0.0; 3],
    };

    /// A turn of `angle` about the line through `origin` along `axis`
    /// (Rodrigues; `axis` is normalised here, a zero axis is the identity).
    pub fn about_axis(axis: [f64; 3], origin: [f64; 3], angle: f64) -> Rigid {
        let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
        if len == 0.0 || angle == 0.0 {
            return Rigid::IDENTITY;
        }
        let [x, y, z] = [axis[0] / len, axis[1] / len, axis[2] / len];
        let (s, c) = angle.sin_cos();
        let k = 1.0 - c;
        let r = [
            [c + x * x * k, x * y * k - z * s, x * z * k + y * s],
            [y * x * k + z * s, c + y * y * k, y * z * k - x * s],
            [z * x * k - y * s, z * y * k + x * s, c + z * z * k],
        ];
        // p -> R (p - o) + o
        let ro = mul_vec(&r, origin);
        Rigid {
            r,
            t: [origin[0] - ro[0], origin[1] - ro[1], origin[2] - ro[2]],
        }
    }

    /// `self` after `first`: `p -> self(first(p))`.
    pub fn after(&self, first: &Rigid) -> Rigid {
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.r[i][k] * first.r[k][j]).sum();
            }
        }
        let rt = mul_vec(&self.r, first.t);
        Rigid {
            r,
            t: [rt[0] + self.t[0], rt[1] + self.t[1], rt[2] + self.t[2]],
        }
    }

    /// The inverse motion (the transpose, since this is rigid).
    pub fn inverse(&self) -> Rigid {
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = self.r[j][i];
            }
        }
        let rt = mul_vec(&r, self.t);
        Rigid {
            r,
            // `0.0 - x`, not `-x`: no negative zeros, so the rest pose is the packer's bytes.
            t: [0.0 - rt[0], 0.0 - rt[1], 0.0 - rt[2]],
        }
    }

    /// Move a point.
    pub fn apply(&self, p: [f64; 3]) -> [f64; 3] {
        let v = mul_vec(&self.r, p);
        [v[0] + self.t[0], v[1] + self.t[1], v[2] + self.t[2]]
    }
}

fn mul_vec(r: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
        r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
        r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
    ]
}

/// One rigid link of the kinematic tree. Its joint turns it about `axis`
/// through `origin`, both given in the rest pose's world frame; parents come
/// before children.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    /// Index of the parent link, or [`WORLD`] for a root.
    pub parent: u32,
    /// Joint axis in the rest pose (need not be unit; zero = a fixed joint).
    pub axis: [f64; 3],
    /// A point on the joint axis in the rest pose.
    pub origin: [f64; 3],
    /// Smallest joint angle allowed, radians.
    pub min: f64,
    /// Largest joint angle allowed, radians.
    pub max: f64,
}

/// One traced instance: a BLAS and the link it rides on.
#[derive(Clone, Copy, Debug)]
pub struct Instance {
    /// Index of the link that carries it, or [`WORLD`].
    pub link: u32,
    /// Absolute index of its BLAS root in the node slab.
    pub blas_root: u32,
    /// Its bounds in its own (rest) frame.
    pub lo: [f32; 3],
    /// See `lo`.
    pub hi: [f32; 3],
    /// A hidden instance keeps its slot but can never be hit.
    pub visible: bool,
}

/// A posed scene: links, the instances riding on them, and the joint angles.
#[derive(Clone, Debug, Default)]
pub struct Rig {
    links: Vec<Link>,
    angles: Vec<f64>,
    instances: Vec<Instance>,
    material_base: u32,
}

/// Floats per link in [`Rig::from_flat`]: parent, axis xyz, origin xyz, min, max.
pub const LINK_FLOATS: usize = 9;
/// Floats per instance in [`Rig::from_flat`]: link, BLAS root, lo xyz, hi xyz, visible.
pub const INSTANCE_FLOATS: usize = 9;

impl Rig {
    /// Build from the two flat tables the JS loader hands over (a negative
    /// parent or link means [`WORLD`]). Fails on a malformed table rather
    /// than tracing garbage.
    pub fn from_flat(links: &[f32], instances: &[f32]) -> Result<Rig, String> {
        if !links.len().is_multiple_of(LINK_FLOATS)
            || !instances.len().is_multiple_of(INSTANCE_FLOATS)
        {
            return Err("rig tables have the wrong length".into());
        }
        let index = |v: f32| if v < 0.0 { WORLD } else { v as u32 };
        let mut out = Rig::default();
        for (i, l) in links.as_chunks::<LINK_FLOATS>().0.iter().enumerate() {
            let parent = index(l[0]);
            if parent != WORLD && parent as usize >= i {
                return Err(format!("link {i}: parent {parent} does not come before it"));
            }
            out.links.push(Link {
                parent,
                axis: [l[1] as f64, l[2] as f64, l[3] as f64],
                origin: [l[4] as f64, l[5] as f64, l[6] as f64],
                min: l[7] as f64,
                max: l[8] as f64,
            });
        }
        out.angles = vec![0.0; out.links.len()];
        for (i, v) in instances
            .as_chunks::<INSTANCE_FLOATS>()
            .0
            .iter()
            .enumerate()
        {
            let link = index(v[0]);
            if link != WORLD && link as usize >= out.links.len() {
                return Err(format!("instance {i}: no link {link}"));
            }
            out.instances.push(Instance {
                link,
                blas_root: v[1] as u32,
                lo: [v[2], v[3], v[4]],
                hi: [v[5], v[6], v[7]],
                visible: v[8] != 0.0,
            });
        }
        Ok(out)
    }

    /// Number of links.
    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Number of instances.
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    /// Set link `i`'s joint angle, clamped to its range. Returns the angle
    /// actually set, or `None` for a link that does not exist.
    pub fn set_angle(&mut self, i: usize, radians: f64) -> Option<f64> {
        let l = self.links.get(i)?;
        let a = if radians.is_finite() {
            radians.clamp(l.min, l.max)
        } else {
            self.angles[i]
        };
        self.angles[i] = a;
        Some(a)
    }

    /// Link `i`'s joint angle.
    pub fn angle(&self, i: usize) -> Option<f64> {
        self.angles.get(i).copied()
    }

    /// Whether each instance is shown, in instance order.
    pub fn instance_visibility(&self) -> Vec<bool> {
        self.instances.iter().map(|i| i.visible).collect()
    }

    /// The colourway's material offset (see [`Rig::set_material_base`]).
    pub fn material_base(&self) -> u32 {
        self.material_base
    }

    /// Show or hide instance `i`.
    pub fn set_visible(&mut self, i: usize, visible: bool) {
        if let Some(inst) = self.instances.get_mut(i) {
            inst.visible = visible;
        }
    }

    /// Offset added to every material index the geometry reports: which of
    /// the back-to-back material tables (one per colourway) is live.
    pub fn set_material_base(&mut self, base: u32) {
        self.material_base = base;
    }

    /// World placement of every link at the current angles: each joint turns
    /// its link about its rest-pose axis, and the turn rides on the parent.
    pub fn fk(&self) -> Vec<Rigid> {
        let mut out: Vec<Rigid> = Vec::with_capacity(self.links.len());
        for (l, &q) in self.links.iter().zip(&self.angles) {
            let local = Rigid::about_axis(l.axis, l.origin, q);
            out.push(if l.parent == WORLD {
                local
            } else {
                out[l.parent as usize].after(&local)
            });
        }
        out
    }

    /// Where each instance sits in the world at the current angles.
    pub fn instance_poses(&self) -> Vec<Rigid> {
        let poses = self.fk();
        self.instances
            .iter()
            .map(|inst| {
                if inst.link == WORLD {
                    Rigid::IDENTITY
                } else {
                    poses[inst.link as usize]
                }
            })
            .collect()
    }

    /// The instance records for the current pose: nodes `0 ..= 2n`, ready for
    /// a partial write at offset 0 of the node slab.
    pub fn records(&self) -> Vec<u8> {
        let poses = self.fk();
        let n = self.instances.len();
        let mut nodes = vec![Node::default(); 1 + 2 * n];
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for (i, inst) in self.instances.iter().enumerate() {
            let to_world = if inst.link == WORLD {
                Rigid::IDENTITY
            } else {
                poses[inst.link as usize]
            };
            let rec = &mut nodes[1 + 2 * i];
            rec.left_or_first = inst.blas_root;
            if inst.visible {
                let (a, b) = world_aabb(inst.lo, inst.hi, &to_world);
                for k in 0..3 {
                    lo[k] = lo[k].min(a[k]);
                    hi[k] = hi[k].max(b[k]);
                }
                rec.aabb_min = [a[0], a[1], a[2], 0.0];
                rec.aabb_max = [b[0], b[1], b[2], 0.0];
            } else {
                // Inside out: the slab test's entry is always past its exit.
                rec.aabb_min = [HIDDEN, HIDDEN, HIDDEN, 0.0];
                rec.aabb_max = [-HIDDEN, -HIDDEN, -HIDDEN, 0.0];
            }

            // World -> local, as the three rows of a 3x4.
            let inv = to_world.inverse();
            let row = |k: usize| {
                [
                    inv.r[k][0] as f32,
                    inv.r[k][1] as f32,
                    inv.r[k][2] as f32,
                    inv.t[k] as f32,
                ]
            };
            let r2 = row(2);
            let m = &mut nodes[2 + 2 * i];
            m.aabb_min = row(0);
            m.aabb_max = row(1);
            m.left_or_first = r2[0].to_bits();
            m.right_or_count = r2[1].to_bits();
            m.is_leaf = r2[2].to_bits();
            m.pad = r2[3].to_bits();
        }
        if lo[0] > hi[0] {
            lo = [0.0; 3];
            hi = [0.0; 3];
        }
        nodes[0] = Node {
            aabb_min: [lo[0], lo[1], lo[2], 0.0],
            aabb_max: [hi[0], hi[1], hi[2], 0.0],
            left_or_first: n as u32,
            right_or_count: self.material_base,
            is_leaf: NODE_INSTANCED,
            pad: 0,
        };
        bytemuck::cast_slice(&nodes).to_vec()
    }
}

/// Far enough out that no ray's slab test passes, small enough to stay
/// finite through `origin * inv_dir`.
const HIDDEN: f32 = 1.0e30;

/// `GpuBvhNode`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Node {
    aabb_min: [f32; 4],
    aabb_max: [f32; 4],
    left_or_first: u32,
    right_or_count: u32,
    is_leaf: u32,
    pad: u32,
}

fn world_aabb(min: [f32; 3], max: [f32; 3], t: &Rigid) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for c in 0..8 {
        let p = [
            if c & 1 == 0 { min[0] } else { max[0] } as f64,
            if c & 2 == 0 { min[1] } else { max[1] } as f64,
            if c & 4 == 0 { min[2] } else { max[2] } as f64,
        ];
        let q = t.apply(p);
        for k in 0..3 {
            lo[k] = lo[k].min(q[k] as f32);
            hi[k] = hi[k].max(q[k] as f32);
        }
    }
    (lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_link() -> Rig {
        #[rustfmt::skip]
        let links = [
            -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -3.0, 3.0,
             0.0, 0.0, 1.0, 0.0, 10.0, 0.0, 5.0, -1.0, 1.0,
        ];
        #[rustfmt::skip]
        let instances = [
             0.0, 5.0, -1.0, -1.0, 0.0, 1.0, 1.0, 5.0, 1.0,
             1.0, 9.0, 10.0, -1.0, 4.0, 20.0, 1.0, 6.0, 1.0,
            -1.0, 12.0, -50.0, -50.0, -2.0, 50.0, 50.0, 0.0, 1.0,
        ];
        Rig::from_flat(&links, &instances).unwrap()
    }

    #[test]
    fn a_child_rides_on_its_parent() {
        let mut rig = two_link();
        rig.set_angle(0, std::f64::consts::FRAC_PI_2);
        let fk = rig.fk();
        // The child's joint origin (10, 0, 5) swings to (0, 10, 5) under a
        // quarter turn of the parent about z.
        let p = fk[1].apply([10.0, 0.0, 5.0]);
        assert!((p[0]).abs() < 1e-9 && (p[1] - 10.0).abs() < 1e-9 && (p[2] - 5.0).abs() < 1e-9);
    }

    #[test]
    fn angles_clamp_to_the_joint_range() {
        let mut rig = two_link();
        assert_eq!(rig.set_angle(1, 2.0), Some(1.0));
        assert_eq!(rig.set_angle(1, -9.0), Some(-1.0));
        assert_eq!(rig.set_angle(1, f64::NAN), Some(-1.0));
        assert_eq!(rig.set_angle(7, 0.0), None);
    }

    #[test]
    fn a_hidden_instance_cannot_be_hit_and_leaves_the_bounds() {
        let mut rig = two_link();
        rig.set_visible(2, false);
        let bytes = rig.records();
        assert_eq!(bytes.len(), (1 + 2 * 3) * NODE_BYTES);
        let nodes: &[Node] = bytemuck::cast_slice(&bytes);
        assert_eq!(nodes[0].left_or_first, 3);
        assert_eq!(nodes[0].is_leaf, NODE_INSTANCED);
        // The desk-sized instance is gone from the union.
        assert!(nodes[0].aabb_min[0] > -2.0);
        let rec = nodes[1 + 2 * 2];
        assert!(rec.aabb_min[0] > rec.aabb_max[0]);
        assert_eq!(rec.left_or_first, 12);
    }

    #[test]
    fn the_material_base_rides_in_the_header() {
        let mut rig = two_link();
        rig.set_material_base(14);
        let bytes = rig.records();
        let nodes: &[Node] = bytemuck::cast_slice(&bytes);
        assert_eq!(nodes[0].right_or_count, 14);
    }

    #[test]
    fn malformed_tables_are_refused() {
        assert!(Rig::from_flat(&[0.0; 8], &[]).is_err());
        // A link whose parent comes after it.
        let links = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert!(Rig::from_flat(&links, &[]).is_err());
        // An instance on a link that is not there.
        let inst = [3.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        assert!(Rig::from_flat(&[], &inst).is_err());
    }
}
