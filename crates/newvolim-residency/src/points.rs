//! Compatibility exports for the former residency-owned overlay rasterizer.
//!
//! New code must import these render models and CPU compositors from
//! [`newvolim_render::overlay`]. Residency retains this module only so downstream callers can
//! migrate without duplicating the large mask payloads or changing persisted data.

pub use newvolim_render::overlay::*;

#[cfg(test)]
mod ownership_tests {
    #[test]
    fn residency_points_is_only_an_explicit_render_compatibility_export() {
        let source = include_str!("points.rs");
        assert!(source.contains("pub use newvolim_render::overlay::*"));
        let forbidden = [
            ["pub ", "struct Marker"].concat(),
            ["fn ", "overlay_marker"].concat(),
            ["fn ", "raycast_masks"].concat(),
        ];
        for forbidden in forbidden {
            assert!(
                !source.contains(&forbidden),
                "residency must not regain render-owned overlay code: {forbidden}"
            );
        }
    }
}
