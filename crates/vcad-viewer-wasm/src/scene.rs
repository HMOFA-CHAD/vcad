//! A baked scene as the renderer sees it: five opaque geometry slabs, a
//! material table and a light rig.
//!
//! The slabs are `vcad_kernel_raytrace::gpu::GpuScene`'s, written by the
//! offline bake and read here as bytes. This crate never interprets them
//! beyond the instance records at the front of the node slab (see
//! [`crate::rig`]); the WGSL that does is that crate's, composed in below.

use kosm_render::gpu::{
    storage_entry, GeometryModule, GeometrySlab, GpuAreaLight, GpuGeometry, GpuMaterial, SceneRef,
};

use crate::rig::{NODES_SLAB, NODE_BYTES, TRIANGLES_SLAB, TRIANGLE_BYTES};

/// vcad's geometry module: trimmed analytic faces and mesh triangles behind
/// rigid instances. The same WGSL `vcad_kernel_raytrace::gpu::BrepGeometry`
/// composes, taken from its source tree so the kernel is not linked.
pub fn module() -> GeometryModule {
    GeometryModule {
        wgsl: format!(
            "{}\n{}",
            include_str!("../../vcad-kernel-raytrace/src/gpu/shaders/surface.wgsl"),
            include_str!("../../vcad-kernel-raytrace/src/gpu/shaders/brep.wgsl"),
        ),
        layout: (1..=5).map(storage_entry).collect(),
    }
}

/// A mesh-only instanced scene, ready to upload.
pub struct SlabScene {
    /// BVH nodes, instance records first. May be longer than what is baked:
    /// the tail is room for tool chunks written later.
    pub nodes: Vec<u8>,
    /// Mesh triangles, with the same kind of tail.
    pub triangles: Vec<u8>,
    /// Every colourway's material table, back to back.
    pub materials: Vec<GpuMaterial>,
    /// The light rig.
    pub lights: Vec<GpuAreaLight>,
}

/// A mesh scene has no analytic surfaces, faces or trim loops, but a
/// zero-length storage buffer is invalid: each of those slabs is one zeroed
/// record nothing indexes.
static EMPTY: [u8; 256] = [0; 256];

impl SlabScene {
    /// Refuse slabs the shader could read out of bounds or misaligned.
    pub fn validate(&self) -> Result<(), String> {
        if self.nodes.len() < 3 * NODE_BYTES || !self.nodes.len().is_multiple_of(NODE_BYTES) {
            return Err(format!(
                "node slab is {} bytes, not a whole number of {NODE_BYTES}-byte nodes",
                self.nodes.len()
            ));
        }
        if self.triangles.is_empty() || !self.triangles.len().is_multiple_of(TRIANGLE_BYTES) {
            return Err(format!(
                "triangle slab is {} bytes, not a whole number of {TRIANGLE_BYTES}-byte triangles",
                self.triangles.len()
            ));
        }
        if self.materials.is_empty() {
            return Err("no materials".into());
        }
        Ok(())
    }
}

impl GpuGeometry for SlabScene {
    fn slabs(&self) -> Vec<GeometrySlab<'_>> {
        let mut out: Vec<GeometrySlab<'_>> = ["Surfaces", "Faces", "", "Trim Vertices", ""]
            .into_iter()
            .map(|label| GeometrySlab {
                label,
                bytes: &EMPTY,
            })
            .collect();
        out[NODES_SLAB] = GeometrySlab {
            label: "BVH Nodes",
            bytes: &self.nodes,
        };
        out[TRIANGLES_SLAB] = GeometrySlab {
            label: "Triangles",
            bytes: &self.triangles,
        };
        out
    }
}

impl<'a> From<&'a SlabScene> for SceneRef<'a> {
    fn from(s: &'a SlabScene) -> Self {
        SceneRef {
            geometry: s,
            materials: &s.materials,
            lights: &s.lights,
            environment: None,
        }
    }
}

/// Floats per material in [`materials_from_flat`].
pub const MATERIAL_FLOATS: usize = 8;

/// Materials from the loader's flat table: `r g b metallic roughness
/// clearcoat clearcoat_roughness finish` each, linear colour. Everything else
/// is the renderer's default dielectric; the grain is the raster tier's
/// (see [`grain_from_flat`]), not the tracer's.
pub fn materials_from_flat(flat: &[f32]) -> Result<Vec<GpuMaterial>, String> {
    if flat.is_empty() || !flat.len().is_multiple_of(MATERIAL_FLOATS) {
        return Err("material table has the wrong length".into());
    }
    Ok(flat
        .as_chunks::<MATERIAL_FLOATS>()
        .0
        .iter()
        .map(|m| GpuMaterial {
            color: [m[0], m[1], m[2], 1.0],
            metallic: m[3],
            roughness: m[4],
            clearcoat: m[5],
            clearcoat_roughness: m[6],
            ..GpuMaterial::default()
        })
        .collect())
}

/// Each material's finish from the loader's flat table (its eighth float):
/// 0 smooth; positive a moulded grain (1 full); negative turned, grooves
/// round the nearest joint axis (-1 full anisotropy).
pub fn grain_from_flat(flat: &[f32]) -> Vec<f32> {
    flat.as_chunks::<MATERIAL_FLOATS>()
        .0
        .iter()
        .map(|m| m[7].clamp(-2.0, 2.0))
        .collect()
}

/// The moving joints' axes from the loader's link table (parent, axis xyz,
/// origin xyz, min, max per link), in the rest frame: origin then unit
/// direction, for the raster tier's turned surfaces.
pub fn axes_from_links(links: &[f32]) -> Vec<[f32; 6]> {
    links
        .as_chunks::<{ crate::rig::LINK_FLOATS }>()
        .0
        .iter()
        .filter_map(|l| {
            let len = (l[1] * l[1] + l[2] * l[2] + l[3] * l[3]).sqrt();
            (len > 1e-9).then(|| [l[4], l[5], l[6], l[1] / len, l[2] / len, l[3] / len])
        })
        .collect()
}

/// Floats per light in [`lights_from_flat`].
pub const LIGHT_FLOATS: usize = 12;

/// Rectangular area lights from the loader's flat table: centre, half-extent
/// `u`, half-extent `v`, emitted radiance (three floats each).
pub fn lights_from_flat(flat: &[f32]) -> Result<Vec<GpuAreaLight>, String> {
    if !flat.len().is_multiple_of(LIGHT_FLOATS) {
        return Err("light table has the wrong length".into());
    }
    Ok(flat
        .as_chunks::<LIGHT_FLOATS>()
        .0
        .iter()
        .map(|l| GpuAreaLight {
            center: [l[0], l[1], l[2], 0.0],
            u: [l[3], l[4], l[5], 0.0],
            v: [l[6], l[7], l[8], 0.0],
            emission: [l[9], l[10], l[11], 0.0],
        })
        .collect())
}
