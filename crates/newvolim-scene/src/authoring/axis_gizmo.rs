//! Reusable axis-constrained point editing in source coordinates. The render adapter supplies
//! projections, keeping camera, placement, units and screen handedness outside the controller.
#[derive(Clone, Copy, Debug)]
pub struct AxisDrag {
    pub point: [f64; 3],
    pub axis: usize,
    start: [f64; 2],
    pixels_per_unit: [f64; 2],
    depth_ratio: f64,
    source_step: f64,
}
impl AxisDrag {
    pub fn begin(
        point: [f64; 3],
        axis: usize,
        start: [f64; 2],
        pixels_per_unit: [f64; 2],
    ) -> Option<Self> {
        let span = pixels_per_unit[0].hypot(pixels_per_unit[1]);
        if axis >= 3
            || !span.is_finite()
            || span < 1e-6
            || point.iter().chain(start.iter()).any(|v| !v.is_finite())
        {
            return None;
        }
        Some(Self {
            point,
            axis,
            start,
            pixels_per_unit,
            depth_ratio: 1.,
            source_step: 1.,
        })
    }
    /// p0 and p1 are the projected source point and source point + one axis unit.
    pub fn perspective(
        point: [f64; 3],
        axis: usize,
        start: [f64; 2],
        p0: [f64; 3],
        p1: [f64; 3],
    ) -> Option<Self> {
        if p0[2] <= 0. || p1[2] <= 0. {
            return None;
        }
        let mut drag = Self::begin(point, axis, start, [p1[0] - p0[0], p1[1] - p0[1]])?;
        drag.depth_ratio = p1[2] / p0[2];
        drag.depth_ratio.is_finite().then_some(drag)
    }
    /// Same camera projection, with a numerically useful source-space sample distance.
    pub fn perspective_scaled(
        point: [f64; 3],
        axis: usize,
        start: [f64; 2],
        p0: [f64; 3],
        p1: [f64; 3],
        step: f64,
    ) -> Option<Self> {
        if !step.is_finite() || step <= 0. {
            return None;
        }
        let mut drag = Self::perspective(point, axis, start, p0, p1)?;
        drag.source_step = step;
        Some(drag)
    }
    pub fn position(self, pointer: [f64; 2]) -> Option<[f64; 3]> {
        if pointer.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let v = self.pixels_per_unit;
        let delta = ((pointer[0] - self.start[0]) * v[0] + (pointer[1] - self.start[1]) * v[1])
            / (v[0] * v[0] + v[1] * v[1]);
        let denominator = self.depth_ratio + delta * (1. - self.depth_ratio);
        if denominator <= 1e-6 {
            return None;
        }
        let delta = delta / denominator;
        let mut p = self.point;
        p[self.axis] += delta * self.source_step;
        p.iter().all(|v| v.is_finite()).then_some(p)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn perspective_drag_inverts_depth_change() {
        let p = [10., 20., 4.];
        let q = [18., 24., 5.];
        let drag = AxisDrag::perspective([1., 2., 3.], 0, [100., 200.], p, q).unwrap();
        // At t=2, homogeneous screen coordinates are (2*q*wq - p*wp)/6.
        let screen = [
            (2. * q[0] * q[2] - p[0] * p[2]) / 6.,
            (2. * q[1] * q[2] - p[1] * p[2]) / 6.,
        ];
        let result = drag
            .position([100. + screen[0] - p[0], 200. + screen[1] - p[1]])
            .unwrap();
        assert!((result[0] - 3.).abs() < 1e-10);
        assert_eq!(result[1..], [2., 3.]);
        assert!(AxisDrag::perspective([0.; 3], 0, [0.; 2], [1., 1., 1.], [1., 1., 2.]).is_none());
        assert!(drag.position([f64::NAN, 0.]).is_none());
    }
    #[test]
    fn projected_axis_handles_rotations_and_reflection() {
        for v in [[3., 4.], [-3., 4.], [0., -5.]] {
            let drag = AxisDrag::begin([1., 2., 3.], 1, [100., 80.], v).unwrap();
            assert_eq!(
                drag.position([100. + v[0] * 2., 80. + v[1] * 2.]),
                Some([1., 4., 3.])
            );
        }
        assert!(AxisDrag::begin([0.; 3], 0, [0.; 2], [0.; 2]).is_none());
        assert!(AxisDrag::begin([0.; 3], 3, [0.; 2], [1.; 2]).is_none());
    }
}
