//! Retained WebGL geometry for high-volume plane objects and tracks.

use super::plane_overlay_scene::{OverlayPointShape, PlaneOverlayScene};
use js_sys::Float32Array;
use wasm_bindgen::JsCast;
use web_sys::{
    WebGl2RenderingContext as Gl, WebGlBuffer, WebGlProgram, WebGlShader, WebGlUniformLocation,
};

const POINT_FLOATS: i32 = 9;
const SEGMENT_FLOATS: i32 = 12;
const POINT_VERTEX: &str = r#"#version 300 es
precision highp float;
layout(location=0) in vec2 position; layout(location=1) in float radiusPixels;
layout(location=2) in vec4 color; layout(location=3) in float shape; layout(location=4) in float flags;
uniform vec2 screenOrigin; uniform vec2 screenU; uniform vec2 screenV; uniform vec2 viewport;
out vec4 pointColor; out float baseRatio; flat out int pointShape; flat out int pointFlags;
void main(){int f=int(flags+.5);float extra=(f&4)!=0?5.:((f&1)!=0?4.:((f&2)!=0?3.:0.));
float outer=max(radiusPixels+extra,.5);vec2 pixel=screenOrigin+screenU*position.x+screenV*position.y;
gl_Position=vec4(pixel.x/viewport.x*2.-1.,1.-pixel.y/viewport.y*2.,0.,1.);gl_PointSize=max(1.,outer*2.);
pointColor=color;baseRatio=radiusPixels/outer;pointShape=int(shape+.5);pointFlags=f;}"#;
const POINT_FRAGMENT: &str = r#"#version 300 es
precision highp float;in vec4 pointColor;in float baseRatio;flat in int pointShape;flat in int pointFlags;out vec4 outputColor;
void main(){vec2 p=gl_PointCoord*2.-1.;float metric=length(p);if(pointShape==1)metric=max(abs(p.x),abs(p.y));
else if(pointShape==2)metric=abs(p.x)+abs(p.y);if(metric>1.)discard;if(metric<=baseRatio){outputColor=vec4(pointColor.rgb*pointColor.a,pointColor.a);return;}
if((pointFlags&4)!=0)outputColor=vec4(0.,.9,1.,1.);else if((pointFlags&1)!=0)outputColor=vec4(1.);
else if((pointFlags&2)!=0)outputColor=vec4(1.,.81,.29,1.);else discard;}"#;
const SEGMENT_VERTEX: &str = r#"#version 300 es
precision highp float;layout(location=0) in vec2 fromPosition;layout(location=1) in vec2 toPosition;
layout(location=2) in float endpoint;layout(location=3) in float side;layout(location=4) in float widthPixels;
layout(location=5) in vec4 color;layout(location=6) in float flags;
uniform vec2 screenOrigin;uniform vec2 screenU;uniform vec2 screenV;uniform vec2 viewport;
out vec4 segmentColor;out float distanceAlong;flat out int segmentFlags;
vec2 project(vec2 p){return screenOrigin+screenU*p.x+screenV*p.y;}
void main(){vec2 a=project(fromPosition),b=project(toPosition),d=b-a;float len=length(d);
vec2 normal=len>.0001?vec2(-d.y,d.x)/len:vec2(0.,1.);vec2 pixel=mix(a,b,endpoint)+normal*side*widthPixels*.5;
gl_Position=vec4(pixel.x/viewport.x*2.-1.,1.-pixel.y/viewport.y*2.,0.,1.);segmentColor=color;
distanceAlong=endpoint*len;segmentFlags=int(flags+.5);}"#;
const SEGMENT_FRAGMENT: &str = r#"#version 300 es
precision highp float;in vec4 segmentColor;in float distanceAlong;flat in int segmentFlags;out vec4 outputColor;
void main(){if((segmentFlags&8)!=0&&mod(distanceAlong,7.)>4.)discard;outputColor=vec4(segmentColor.rgb*segmentColor.a,segmentColor.a);}"#;

struct OverlayProgram {
    value: WebGlProgram,
    origin: Option<WebGlUniformLocation>,
    u: Option<WebGlUniformLocation>,
    v: Option<WebGlUniformLocation>,
    viewport: Option<WebGlUniformLocation>,
}
pub(super) struct PlaneOverlayPrograms {
    points: OverlayProgram,
    segments: OverlayProgram,
}
#[derive(Default)]
pub(super) struct PlaneOverlayGpu {
    point_buffer: Option<WebGlBuffer>,
    segment_buffer: Option<WebGlBuffer>,
    point_count: i32,
    segment_vertices: i32,
    bytes: usize,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct OverlayDrawStats {
    pub draw_calls: u64,
    pub primitives: u64,
    pub points: u64,
    pub segments: u64,
}

impl PlaneOverlayPrograms {
    pub(super) fn new(gl: &Gl) -> Result<Self, String> {
        Ok(Self {
            points: OverlayProgram::new(gl, POINT_VERTEX, POINT_FRAGMENT)?,
            segments: OverlayProgram::new(gl, SEGMENT_VERTEX, SEGMENT_FRAGMENT)?,
        })
    }
}
impl PlaneOverlayGpu {
    pub(super) fn delete(&mut self, gl: &Gl) {
        if let Some(buffer) = self.point_buffer.take() {
            gl.delete_buffer(Some(&buffer));
        }
        if let Some(buffer) = self.segment_buffer.take() {
            gl.delete_buffer(Some(&buffer));
        }
        self.point_count = 0;
        self.segment_vertices = 0;
        self.bytes = 0;
    }

    pub(super) fn upload(&mut self, gl: &Gl, scene: &PlaneOverlayScene) -> Result<usize, String> {
        let points = pack_points(scene);
        let segments = pack_segments(scene);
        self.point_count = scene.points.len().min(i32::MAX as usize) as i32;
        self.segment_vertices = scene
            .segments
            .len()
            .saturating_mul(6)
            .min(i32::MAX as usize) as i32;
        upload_buffer(gl, &mut self.point_buffer, &points)?;
        upload_buffer(gl, &mut self.segment_buffer, &segments)?;
        self.bytes = (points.len() + segments.len()).saturating_mul(4);
        Ok(self.bytes)
    }

    pub(super) fn byte_len(&self) -> usize {
        self.bytes
    }

    pub(super) fn scene_byte_len(scene: &PlaneOverlayScene) -> usize {
        scene
            .points
            .len()
            .saturating_mul(POINT_FLOATS as usize)
            .saturating_add(
                scene
                    .segments
                    .len()
                    .saturating_mul(6)
                    .saturating_mul(SEGMENT_FLOATS as usize),
            )
            .saturating_mul(4)
    }
    pub(super) fn draw(
        &self,
        gl: &Gl,
        programs: &PlaneOverlayPrograms,
        camera: [f32; 6],
        viewport: [u32; 2],
    ) -> OverlayDrawStats {
        let mut stats = OverlayDrawStats::default();
        if self.segment_vertices > 0 {
            if let Some(buffer) = self.segment_buffer.as_ref() {
                programs.segments.bind(gl, camera, viewport);
                gl.bind_buffer(Gl::ARRAY_BUFFER, Some(buffer));
                let s = SEGMENT_FLOATS * 4;
                attribute(gl, 0, 2, s, 0);
                attribute(gl, 1, 2, s, 8);
                attribute(gl, 2, 1, s, 16);
                attribute(gl, 3, 1, s, 20);
                attribute(gl, 4, 1, s, 24);
                attribute(gl, 5, 4, s, 28);
                attribute(gl, 6, 1, s, 44);
                gl.draw_arrays(Gl::TRIANGLES, 0, self.segment_vertices);
                disable_attributes(gl, 7);
                stats.draw_calls += 1;
                stats.segments += (self.segment_vertices / 6) as u64;
                stats.primitives += stats.segments;
            }
        }
        if self.point_count > 0 {
            if let Some(buffer) = self.point_buffer.as_ref() {
                programs.points.bind(gl, camera, viewport);
                gl.bind_buffer(Gl::ARRAY_BUFFER, Some(buffer));
                let s = POINT_FLOATS * 4;
                attribute(gl, 0, 2, s, 0);
                attribute(gl, 1, 1, s, 8);
                attribute(gl, 2, 4, s, 12);
                attribute(gl, 3, 1, s, 28);
                attribute(gl, 4, 1, s, 32);
                gl.draw_arrays(Gl::POINTS, 0, self.point_count);
                disable_attributes(gl, 5);
                stats.draw_calls += 1;
                stats.points += self.point_count as u64;
                stats.primitives += stats.points;
            }
        }
        stats
    }
}
impl OverlayProgram {
    fn new(gl: &Gl, vs: &str, fs: &str) -> Result<Self, String> {
        let v = compile(gl, Gl::VERTEX_SHADER, vs)?;
        let f = compile(gl, Gl::FRAGMENT_SHADER, fs)?;
        let value = gl
            .create_program()
            .ok_or("WebGL could not allocate an overlay program")?;
        gl.attach_shader(&value, &v);
        gl.attach_shader(&value, &f);
        gl.link_program(&value);
        gl.delete_shader(Some(&v));
        gl.delete_shader(Some(&f));
        if !gl
            .get_program_parameter(&value, Gl::LINK_STATUS)
            .as_bool()
            .unwrap_or(false)
        {
            return Err(gl
                .get_program_info_log(&value)
                .unwrap_or_else(|| "WebGL overlay program link failed".into()));
        }
        let uniform = |n| gl.get_uniform_location(&value, n);
        Ok(Self {
            origin: uniform("screenOrigin"),
            u: uniform("screenU"),
            v: uniform("screenV"),
            viewport: uniform("viewport"),
            value,
        })
    }
    fn bind(&self, gl: &Gl, c: [f32; 6], vp: [u32; 2]) {
        gl.use_program(Some(&self.value));
        gl.uniform2f(self.origin.as_ref(), c[0], c[1]);
        gl.uniform2f(self.u.as_ref(), c[2], c[3]);
        gl.uniform2f(self.v.as_ref(), c[4], c[5]);
        gl.uniform2f(self.viewport.as_ref(), vp[0] as f32, vp[1] as f32);
    }
}
/// The overlay draws with the default vertex array, which the warp pass also uses: leaving
/// arrays enabled there would make later draws read this overlay's (possibly deleted) buffer.
fn disable_attributes(gl: &Gl, count: u32) {
    for index in 0..count {
        gl.disable_vertex_attrib_array(index);
    }
}
fn attribute(gl: &Gl, index: u32, n: i32, stride: i32, offset: i32) {
    gl.enable_vertex_attrib_array(index);
    gl.vertex_attrib_pointer_with_i32(index, n, Gl::FLOAT, false, stride, offset);
}
fn upload_buffer(gl: &Gl, buffer: &mut Option<WebGlBuffer>, values: &[f32]) -> Result<(), String> {
    if values.is_empty() {
        return Ok(());
    }
    if buffer.is_none() {
        *buffer = gl.create_buffer();
    }
    let value = buffer
        .as_ref()
        .ok_or("WebGL could not allocate an overlay buffer")?;
    gl.bind_buffer(Gl::ARRAY_BUFFER, Some(value));
    unsafe {
        let view = Float32Array::view(values);
        gl.buffer_data_with_array_buffer_view(
            Gl::ARRAY_BUFFER,
            view.unchecked_ref(),
            Gl::STATIC_DRAW,
        );
    }
    Ok(())
}
fn compile(gl: &Gl, kind: u32, source: &str) -> Result<WebGlShader, String> {
    let shader = gl
        .create_shader(kind)
        .ok_or("WebGL could not allocate an overlay shader")?;
    gl.shader_source(&shader, source);
    gl.compile_shader(&shader);
    if gl
        .get_shader_parameter(&shader, Gl::COMPILE_STATUS)
        .as_bool()
        .unwrap_or(false)
    {
        Ok(shader)
    } else {
        Err(gl
            .get_shader_info_log(&shader)
            .unwrap_or_else(|| "WebGL overlay shader compilation failed".into()))
    }
}
fn pack_points(scene: &PlaneOverlayScene) -> Vec<f32> {
    let mut out = Vec::with_capacity(scene.points.len() * POINT_FLOATS as usize);
    for p in &scene.points {
        out.extend_from_slice(&p.position);
        out.push(p.radius_pixels);
        out.extend(p.rgba.map(|v| f32::from(v) / 255.));
        out.push(match p.shape {
            OverlayPointShape::Circle => 0.,
            OverlayPointShape::Square => 1.,
            OverlayPointShape::Diamond => 2.,
        });
        out.push(f32::from(p.flags));
    }
    out
}
fn pack_segments(scene: &PlaneOverlayScene) -> Vec<f32> {
    let mut out = Vec::with_capacity(scene.segments.len() * 6 * SEGMENT_FLOATS as usize);
    for s in &scene.segments {
        for (endpoint, side) in [
            (0., -1.),
            (0., 1.),
            (1., -1.),
            (1., -1.),
            (0., 1.),
            (1., 1.),
        ] {
            out.extend_from_slice(&s.from);
            out.extend_from_slice(&s.to);
            out.push(endpoint);
            out.push(side);
            out.push(s.width_pixels);
            out.extend(s.rgba.map(|v| f32::from(v) / 255.));
            out.push(f32::from(s.flags));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::plane_overlay_scene::{
        OverlayPointPrimitive, OverlaySegmentPrimitive, OVERLAY_DASHED, OVERLAY_SELECTED,
    };
    use super::*;
    use newvolim_protocol::OrthogonalPlane as Plane;
    #[test]
    fn packed_records_have_fixed_layouts() {
        let s = PlaneOverlayScene {
            plane: Plane::Xy,
            cut: 0,
            layer_names: vec![],
            points: vec![OverlayPointPrimitive {
                position: [1., 2.],
                radius_pixels: 3.,
                rgba: [1, 2, 3, 4],
                shape: OverlayPointShape::Circle,
                layer: None,
                flags: OVERLAY_SELECTED,
            }],
            segments: vec![OverlaySegmentPrimitive {
                from: [1., 2.],
                to: [3., 4.],
                width_pixels: 1.,
                rgba: [1, 2, 3, 4],
                flags: OVERLAY_DASHED,
            }],
        };
        assert_eq!(pack_points(&s).len(), 9);
        assert_eq!(pack_segments(&s).len(), 72);
        assert_eq!(pack_points(&s)[8], OVERLAY_SELECTED as f32);
        assert_eq!(pack_segments(&s)[11], OVERLAY_DASHED as f32);
    }
}

/// The instanced point/segment overlay on its own transparent WebGL canvas, for panes whose
/// image is not drawn by the plane renderer (the 3D view). Primitive positions are in CSS pixels
/// of the canvas; one draw call per primitive kind.
pub(in crate::app) struct ScreenOverlayLayer {
    gl: Gl,
    programs: PlaneOverlayPrograms,
    gpu: PlaneOverlayGpu,
}

impl ScreenOverlayLayer {
    pub(in crate::app) fn new(canvas: &web_sys::HtmlCanvasElement) -> Result<Self, String> {
        let options = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&options, &"premultipliedAlpha".into(), &true.into());
        let _ = js_sys::Reflect::set(&options, &"antialias".into(), &true.into());
        let gl = canvas
            .get_context_with_context_options("webgl2", &options)
            .map_err(|_| "WebGL2 is unavailable for the overlay".to_owned())?
            .ok_or("WebGL2 is unavailable for the overlay")?
            .dyn_into::<Gl>()
            .map_err(|_| "the overlay context is not WebGL2".to_owned())?;
        let programs = PlaneOverlayPrograms::new(&gl)?;
        Ok(Self { gl, programs, gpu: PlaneOverlayGpu::default() })
    }

    /// Upload `scene` and draw it over a cleared canvas of `backing` device pixels, where one
    /// CSS pixel is `scale` device pixels.
    pub(in crate::app) fn draw(&mut self, scene: &PlaneOverlayScene, backing: [u32; 2], scale: f32) -> Result<(), String> {
        let gl = &self.gl;
        gl.viewport(0, 0, backing[0] as i32, backing[1] as i32);
        gl.clear_color(0.0, 0.0, 0.0, 0.0);
        gl.clear(Gl::COLOR_BUFFER_BIT);
        if scene.is_empty() {
            return Ok(());
        }
        gl.enable(Gl::BLEND);
        gl.blend_func(Gl::ONE, Gl::ONE_MINUS_SRC_ALPHA);
        self.gpu.upload(gl, scene)?;
        self.gpu.draw(gl, &self.programs, [0.0, 0.0, scale, 0.0, 0.0, scale], backing);
        Ok(())
    }
}

impl Drop for ScreenOverlayLayer {
    fn drop(&mut self) {
        self.gpu.delete(&self.gl);
    }
}
