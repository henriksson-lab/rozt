//! Browser pixel geometry shared by render surfaces and application render orchestration.

const MAX_FRAME_SIDE: u32 = 4096;
pub(in crate::app) const VOLUME_WHEEL_ZOOM_FACTOR: f32 = 1.019_244_9;

pub(in crate::app) fn physical_size(element: &web_sys::Element) -> (u32, u32) {
    let scale = web_sys::window()
        .map(|window| window.device_pixel_ratio())
        .unwrap_or(1.0)
        .max(0.5);
    let size = |css: i32| ((css.max(1) as f64 * scale).floor() as u32).clamp(1, MAX_FRAME_SIDE);
    (size(element.client_width()), size(element.client_height()))
}

/// CSS pixel extent for a server-rendered image; browser layout performs the final scaling.
pub(in crate::app) fn css_display_size(element: &web_sys::Element) -> (u32, u32) {
    let size = |css: i32| {
        u32::try_from(css.max(1))
            .unwrap_or(1)
            .clamp(1, MAX_FRAME_SIDE)
    };
    (size(element.client_width()), size(element.client_height()))
}
