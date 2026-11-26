//! The 2D move/rotate gizmo shared by knot editing and layer pose editing.
//!
//! One look and one hit test: a centre cross (drag to move), a ring with a knob (drag to rotate
//! about the centre) and a small square handle left of the ring (drag to move the rotation
//! centre itself). No part needs a modifier key. Sizes are screen pixels, independent of zoom.
//! Callers draw it in their own SVG frame: `pixel` is the frame's units per screen pixel.
use leptos::prelude::*;

pub(in crate::app) const RING_PX: f64 = 38.0;
pub(in crate::app) const CENTRE_PX: f64 = 10.0;
pub(in crate::app) const RING_TOLERANCE_PX: f64 = 7.0;
/// Pivot handle: a square of this half size, left of the ring.
const PIVOT_HALF_PX: f64 = 5.0;
const PIVOT_OFFSET_PX: f64 = RING_PX + 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum GizmoPart {
    /// Move (translate).
    Centre,
    /// Rotate about the centre.
    Ring,
    /// Move the rotation centre only.
    Pivot,
}

impl GizmoPart {
    /// CSS cursor shown over this part.
    pub(in crate::app) fn cursor(self) -> &'static str {
        match self {
            Self::Centre => "move",
            Self::Ring => ROTATE_CURSOR,
            Self::Pivot => "crosshair",
        }
    }
}

/// A circular-arrow cursor (CSS has no rotate cursor), with a fallback.
const ROTATE_CURSOR: &str = "url(\"data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='24' height='24' viewBox='0 0 24 24'><path d='M19 12a7 7 0 1 1-2.05-4.95' fill='none' stroke='black' stroke-width='4'/><path d='M19 12a7 7 0 1 1-2.05-4.95' fill='none' stroke='white' stroke-width='2'/><path d='M14 3l4 4-5 1z' fill='white' stroke='black' stroke-width='1'/></svg>\") 12 12, grab";

/// Which part of a gizmo centred at `centre` is under `at` (both in the caller's frame).
pub(in crate::app) fn hit(at: [f64; 2], centre: [f64; 2], pixel: f64) -> Option<GizmoPart> {
    let pixel = pixel.max(1e-12);
    let dx = (at[0] - centre[0]) / pixel;
    let dy = (at[1] - centre[1]) / pixel;
    if (dx + PIVOT_OFFSET_PX).abs() <= PIVOT_HALF_PX + 3.0 && dy.abs() <= PIVOT_HALF_PX + 3.0 {
        return Some(GizmoPart::Pivot);
    }
    let distance = dx.hypot(dy);
    if distance <= CENTRE_PX {
        Some(GizmoPart::Centre)
    } else if (distance - RING_PX).abs() <= RING_TOLERANCE_PX {
        Some(GizmoPart::Ring)
    } else {
        None
    }
}

/// Presentation of one gizmo.
pub(in crate::app) struct GizmoLook {
    pub(in crate::app) colour: &'static str,
    /// Part under the pointer or being dragged: drawn thicker.
    pub(in crate::app) highlight: Option<GizmoPart>,
    pub(in crate::app) centre_title: String,
    pub(in crate::app) ring_title: String,
    pub(in crate::app) pivot_title: String,
    /// Text drawn beside the gizmo (e.g. the angle while rotating).
    pub(in crate::app) readout: Option<String>,
}

/// SVG group of the gizmo centred at `(x, y)` in the caller's frame.
pub(in crate::app) fn view(x: f64, y: f64, pixel: f64, look: GizmoLook) -> AnyView {
    let arm = CENTRE_PX * pixel;
    let ring = RING_PX * pixel;
    let width = |part: GizmoPart, base: f64| {
        if look.highlight == Some(part) { (base + 1.5) * pixel } else { base * pixel }
    };
    let colour = look.colour;
    let pivot_x = x - PIVOT_OFFSET_PX * pixel;
    let half = PIVOT_HALF_PX * pixel;
    view! {
        <g class="plane-gizmo">
            <circle class="plane-gizmo-ring" cx=x cy=y r=ring fill="none" stroke=colour
                stroke-opacity="0.85" stroke-width=width(GizmoPart::Ring, 2.0)>
                <title>{look.ring_title}</title>
            </circle>
            <circle cx=x + ring cy=y r=3.5 * pixel fill=colour>
                <title>"Drag the ring to rotate"</title>
            </circle>
            <circle class="plane-gizmo-centre-disc" cx=x cy=y r=arm fill=colour fill-opacity="0.12" stroke="none">
                <title>{look.centre_title}</title>
            </circle>
            <line x1=x - arm y1=y x2=x + arm y2=y stroke=colour stroke-width=width(GizmoPart::Centre, 2.0)/>
            <line x1=x y1=y - arm x2=x y2=y + arm stroke=colour stroke-width=width(GizmoPart::Centre, 2.0)/>
            <line x1=pivot_x + half y1=y x2=x - ring y2=y stroke=colour stroke-opacity="0.5"
                stroke-width=1.0 * pixel stroke-dasharray=format!("{} {}", 2.0 * pixel, 2.0 * pixel)/>
            <rect class="plane-gizmo-pivot" x=pivot_x - half y=y - half width=2.0 * half height=2.0 * half
                fill="rgba(0,0,0,0.35)" stroke=colour stroke-width=width(GizmoPart::Pivot, 1.5)>
                <title>{look.pivot_title}</title>
            </rect>
            {look.readout.map(|text| view! {
                <text x=x + ring + 8.0 * pixel y=y - ring - 4.0 * pixel fill=colour font-size=12.0 * pixel
                    paint-order="stroke" stroke="rgba(0,0,0,0.7)" stroke-width=3.0 * pixel>{text}</text>
            })}
        </g>
    }
    .into_any()
}
