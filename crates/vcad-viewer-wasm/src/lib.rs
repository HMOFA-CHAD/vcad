//! vcad's WebGPU path tracer as a browser viewer.
//!
//! kosm-render's GPU tier, vcad's instanced geometry WGSL, and a rig that
//! poses a baked scene by rewriting its instance records. No CAD kernel: the
//! geometry arrives as slabs an offline bake packed
//! (`vcad-kernel-raytrace`'s `bake_instanced` example), and everything this
//! crate does to them at runtime is a partial buffer write.
//!
//! The browser half ([`web`], wasm32 only) is a thin `wasm-bindgen` surface
//! that `packages/viewer` wraps; the rest builds and is tested natively.

#![warn(missing_docs)]

pub mod raster;
pub mod rig;
pub mod scene;
pub mod studio;

#[cfg(target_arch = "wasm32")]
pub mod web;
