/// One physical annotation position after the active camera has projected it into the frame.
/// `ray_distance` is measured from the same ray origin and in the same physical units as the
/// volume's [`DepthAttachment::RayDistanceF32`] attachment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectedAnnotationVertex {
    pub pixel: [f32; 2],
    pub ray_distance: f32,
}

/// Fixed portable GPU record shared with Palace's bounded WGPU annotation pass.
///
/// Its thirteen words are `{kind, nonzero_id, 0x00RRGGBB, radius_bits, ax, ay, ad, bx, by, bd,
/// cx, cy, cd}`, where every float is IEEE-754 bits. `nonzero_id` is the reversible scene ID
/// plus one because zero remains the GPU attachment's no-annotation sentinel. Per-vertex depth
/// permits the GPU to interpolate slanted lines and triangles before comparing them to
/// first-opacity depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PortableAnnotationPrimitive {
    pub kind: PortableAnnotationPrimitiveKind,
    pub annotation_id: u32,
    pub color_srgb: [u8; 3],
    pub radius: f32,
    pub vertices: [ProjectedAnnotationVertex; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum PortableAnnotationPrimitiveKind {
    Point = 1,
    Segment = 2,
    Triangle = 3,
}

impl PortableAnnotationPrimitive {
    pub const WORDS: usize = 13;

    pub const fn words(self) -> [u32; Self::WORDS] {
        [
            self.kind as u32,
            self.annotation_id,
            u32::from_be_bytes([
                0,
                self.color_srgb[0],
                self.color_srgb[1],
                self.color_srgb[2],
            ]),
            self.radius.to_bits(),
            self.vertices[0].pixel[0].to_bits(),
            self.vertices[0].pixel[1].to_bits(),
            self.vertices[0].ray_distance.to_bits(),
            self.vertices[1].pixel[0].to_bits(),
            self.vertices[1].pixel[1].to_bits(),
            self.vertices[1].ray_distance.to_bits(),
            self.vertices[2].pixel[0].to_bits(),
            self.vertices[2].pixel[1].to_bits(),
            self.vertices[2].ray_distance.to_bits(),
        ]
    }
}
