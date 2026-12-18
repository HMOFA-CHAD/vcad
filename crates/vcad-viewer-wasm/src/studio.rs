//! The studio look: the product on the page's own colour, lit by a rig that
//! turns with the camera, with only its shadow for a floor.
//!
//! One definition for the live viewer and the stills renderer, so the two are
//! one look. It is the Blender studio Cam approved (muni-shop
//! `render/studio.py`, now only the reference) carried over to kosm-render:
//! a key 50° off the lens, a soft top, an orange rim and a cool rim behind,
//! the page colour as a dim room fill, AgX tone, and a shadow-catcher floor.

use kosm_render::gpu::{GpuAreaLight, GpuRenderState, BACKGROUND_BLACK};
use kosm_render::tone::Tone;

/// Which page the product sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    /// `#0b0907`.
    Dark,
    /// `#f3eee4`.
    Light,
}

impl Theme {
    /// From the viewer's numbering: 1 dark, 2 light (0 is "no studio").
    pub fn from_index(i: u32) -> Option<Theme> {
        match i {
            1 => Some(Theme::Dark),
            2 => Some(Theme::Light),
            _ => None,
        }
    }

    /// The page colour, display-encoded (sRGB bytes / 255). The background
    /// is exactly this at every pixel the product and its shadow leave alone.
    pub fn page(self) -> [f32; 3] {
        let hex: [u8; 3] = match self {
            Theme::Dark => [0x0b, 0x09, 0x07],
            Theme::Light => [0xf3, 0xee, 0xe4],
        };
        hex.map(|b| b as f32 / 255.0)
    }

    /// The room fill: the page colour, linear, at the strength the product
    /// is lit by from every direction the rig does not cover. It bounces the
    /// theme into the product and is never seen.
    pub fn fill(self) -> [f32; 3] {
        let k = match self {
            Theme::Dark => 0.6,
            Theme::Light => 0.35,
        };
        self.page().map(|c| srgb_to_linear(c) * k)
    }
}

/// sRGB transfer, display to linear.
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// One panel of the rig, in the studio's own terms.
struct Panel {
    /// Degrees around the product from the camera's azimuth.
    azimuth: f32,
    /// Degrees above the horizontal, seen from the product's centre.
    elevation: f32,
    /// Distance from the centre, in product diagonals.
    distance: f32,
    /// Width (horizontal) and height, in product diagonals.
    size: [f32; 2],
    colour: [f32; 3],
    /// Blender area-light watts, dark page then light page.
    watts: [f32; 2],
}

const RIG: [Panel; 4] = [
    // key
    Panel {
        azimuth: 50.0,
        elevation: 38.0,
        distance: 1.5,
        size: [1.4, 1.4],
        colour: [1.0, 0.98, 0.95],
        watts: [45.0, 60.0],
    },
    // top
    Panel {
        azimuth: 0.0,
        elevation: 88.0,
        distance: 1.6,
        size: [1.8, 1.8],
        colour: [1.0, 1.0, 1.0],
        watts: [22.0, 30.0],
    },
    // rim left, muni orange
    Panel {
        azimuth: 162.0,
        elevation: 18.0,
        distance: 1.4,
        size: [0.12, 1.6],
        colour: [1.0, 0.24, 0.0],
        watts: [84.0, 35.0],
    },
    // rim right, cool
    Panel {
        azimuth: -140.0,
        elevation: 16.0,
        distance: 1.4,
        size: [0.18, 1.6],
        colour: [0.95, 0.97, 1.0],
        watts: [96.0, 40.0],
    },
];

/// Radiance per Blender watt per square metre of panel, times `pi`: a Cycles
/// area light of `P` watts and area `A` emits `P / (pi A)`. Taken as is, with
/// no fitting. Against `studio.py --match viewer`'s single-AgX PNG master the
/// Lymb Pro hero lands within a few levels on most faces (rim side 156 vs
/// 156, sphere 180 vs 174, upper end caps 124 vs 128 of 255) once the
/// catcher floor bounces as Cycles' does; a few local patches still differ
/// by about 25 levels (the lower cap darker, the base's key side brighter),
/// independent of the firefly clamp. The shop's earlier WebPs were AgX'd
/// twice, which no single exposure reproduces: it changed the key-to-rim
/// balance, not just the level.
pub const RADIANCE_PER_WATT: f32 = 1.0;

/// The edge bevel's radius, millimetres: `studio.py`'s Bevel node.
pub const BEVEL_MM: f32 = 0.6;
/// How far either way roughness wanders: `studio.py`'s noise map range.
pub const GRAIN_AMPLITUDE: f32 = 0.04;
/// The roughness grain's cell, millimetres. Blender's noise (scale 180 over a
/// link's bounds) is finer, but it is filtered by many samples a pixel; at
/// a cell under a pixel this value noise aliases into speckle, so it is kept
/// at a size a product shot resolves as a soft mottle.
pub const GRAIN_CELL_MM: f32 = 4.0;

/// The studio set for one product: its theme, where the rig is centred and
/// how big the product is. Fixed for a scene, so the lights do not swim as
/// the arm moves.
#[derive(Clone, Copy, Debug)]
pub struct Studio {
    /// The page the product sits on.
    pub theme: Theme,
    /// What the rig is aimed at, world units (mm).
    pub center: [f32; 3],
    /// The product's bounding-box diagonal, world units (mm).
    pub diagonal: f32,
    /// World units per metre (1000 for a scene in mm).
    pub units_per_metre: f32,
    /// Multiplies every panel's radiance.
    pub exposure: f32,
}

impl Studio {
    /// The four panels for a camera at `camera_azimuth` radians (the angle of
    /// the eye about the centre, measured from +X toward +Y, Z up).
    pub fn lights(&self, camera_azimuth: f32) -> Vec<GpuAreaLight> {
        let s = self.diagonal;
        let s_m = s / self.units_per_metre;
        let dark = matches!(self.theme, Theme::Dark);
        RIG.iter()
            .map(|p| {
                let az = camera_azimuth + p.azimuth.to_radians();
                let el = p.elevation.to_radians();
                let d = [el.cos() * az.cos(), el.cos() * az.sin(), el.sin()];
                let c = self.center;
                let r = p.distance * s;
                let center = [c[0] + d[0] * r, c[1] + d[1] * r, c[2] + d[2] * r];
                // A frame across the direction: `right` horizontal, `up` the
                // rest. cross(up, right) = -d, so the panel faces the centre.
                let right = [-az.sin(), az.cos(), 0.0];
                let up = cross(d, right);
                let (w, h) = (p.size[0] * s * 0.5, p.size[1] * s * 0.5);
                let area_m2 = (p.size[0] * s_m) * (p.size[1] * s_m);
                let watts = if dark { p.watts[0] } else { p.watts[1] };
                let l =
                    self.exposure * RADIANCE_PER_WATT * watts / (std::f32::consts::PI * area_m2);
                GpuAreaLight {
                    center: [center[0], center[1], center[2], 0.0],
                    u: [up[0] * h, up[1] * h, up[2] * h, 0.0],
                    v: [right[0] * w, right[1] * w, right[2] * w, 0.0],
                    emission: [p.colour[0] * l, p.colour[1] * l, p.colour[2] * l, 0.0],
                }
            })
            .collect()
    }

    /// Everything but the lights: no background (black, zero coverage, the
    /// page goes in after), the floor as a shadow catcher, straight alpha,
    /// AgX, the room fill, the panels kept out of the camera's sight, and
    /// the studio finish (0.6 mm edge bevel, roughness grain of ±0.04).
    pub fn apply(&self, state: &mut GpuRenderState) {
        let fill = self.theme.fill();
        state.background_mode = BACKGROUND_BLACK;
        state.set_shadow_catcher(Some(self.shadow_fade()));
        state.set_straight_alpha(true);
        state.set_tone(Tone::Agx);
        state.set_camera_visible_lights(false);
        state.env_zenith = [fill[0], fill[1], fill[2], 0.0];
        state.env_horizon = state.env_zenith;
        state.env_ground = state.env_zenith;
        state.env_intensity = 1.0;
        let mm = self.units_per_metre / 1000.0;
        state.set_studio_finish(BEVEL_MM * mm, GRAIN_AMPLITUDE, GRAIN_CELL_MM * mm);
        // Cycles clamps indirect samples at 8, scaled as a whole; kosm's
        // clamp is per channel, which would grey the orange rim's bounce.
        // Loose enough to leave it be.
        state.firefly_clamp = 64.0;
    }

    /// The radii the floor shadow fades out between, from the base centre
    /// (the world origin) on the floor.
    pub fn shadow_fade(&self) -> (f32, f32) {
        (0.18 * self.diagonal, 0.6 * self.diagonal)
    }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn studio() -> Studio {
        Studio {
            theme: Theme::Dark,
            center: [100.0, 0.0, 200.0],
            diagonal: 900.0,
            units_per_metre: 1000.0,
            exposure: 1.0,
        }
    }

    #[test]
    fn panels_face_the_centre() {
        let st = studio();
        for l in st.lights(0.3) {
            let n = cross([l.u[0], l.u[1], l.u[2]], [l.v[0], l.v[1], l.v[2]]);
            let to_c = [
                st.center[0] - l.center[0],
                st.center[1] - l.center[1],
                st.center[2] - l.center[2],
            ];
            let dot = n[0] * to_c[0] + n[1] * to_c[1] + n[2] * to_c[2];
            assert!(dot > 0.0, "a panel faces away: {l:?}");
        }
    }

    #[test]
    fn the_rig_turns_with_the_camera() {
        let st = studio();
        let a = st.lights(0.0);
        let b = st.lights(1.0);
        // The key keeps its place relative to the camera: same height, same
        // distance, rotated by the camera's turn.
        let ka = [a[0].center[0] - 100.0, a[0].center[1]];
        let kb = [b[0].center[0] - 100.0, b[0].center[1]];
        let turned = [
            ka[0] * 1f32.cos() - ka[1] * 1f32.sin(),
            ka[0] * 1f32.sin() + ka[1] * 1f32.cos(),
        ];
        assert!((turned[0] - kb[0]).abs() < 1e-2 && (turned[1] - kb[1]).abs() < 1e-2);
        assert!((a[0].center[2] - b[0].center[2]).abs() < 1e-3);
    }

    #[test]
    fn pages_are_the_exact_hex() {
        assert_eq!(
            Theme::Dark.page().map(|c| (c * 255.0).round() as u8),
            [11, 9, 7]
        );
        assert_eq!(
            Theme::Light.page().map(|c| (c * 255.0).round() as u8),
            [243, 238, 228]
        );
    }
}
