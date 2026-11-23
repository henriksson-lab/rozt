//! GPU evaluation of B-spline displaced image layers in retained 2D panes.
//!
//! Each warped tile is one 3D source sub-box (`TEXTURE_3D`, R32UI or R32F) plus a conservative
//! pane-space quad. The fragment shader maps its pane point to the layer's physical frame,
//! adds the cubic B-spline displacement read from a tiny RG32F control-grid texture, maps the
//! displaced point to the level voxel and fetches the nearest voxel if it lies in this box.
//! Overlapping quads therefore never double-blend: a fragment samples exactly one box.

use crate::app::services::raw_plane_pipeline::{RawPlaneTile, RawWarpField, RawWarpSpec};
use js_sys::{Float32Array, Object, Uint32Array};
use newvolim_protocol::SourceChunkValues;
use std::sync::Arc;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{WebGl2RenderingContext as Gl, WebGlProgram, WebGlTexture, WebGlUniformLocation};

const WARP_VERTEX: &str = r#"#version 300 es
precision highp float;
uniform mat3x2 cameraFrame; uniform vec2 viewport; uniform vec2 quadOrigin; uniform vec2 quadU; uniform vec2 quadV;
const vec2 points[4] = vec2[4](vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
out vec2 paneWorld;
void main(){ vec2 p=points[gl_VertexID]; vec2 w=quadOrigin+quadU*p.x+quadV*p.y; paneWorld=w;
  vec2 pixel=cameraFrame[0]+cameraFrame[1]*w.x+cameraFrame[2]*w.y;
  gl_Position=vec4(pixel.x/viewport.x*2.-1.,1.-pixel.y/viewport.y*2.,0.,1.); }
"#;

const WARP_FRAGMENT_COMMON: &str = r#"
uniform highp sampler2D field;
uniform vec3 physOrigin; uniform vec3 physH; uniform vec3 physV;
uniform mat3 voxLinear; uniform vec3 voxOffset; uniform ivec3 boxOrigin; uniform ivec3 boxSize;
uniform bool hasField; uniform ivec2 fieldAxes; uniform vec2 fieldOrigin; uniform vec2 fieldInvSpacing; uniform ivec2 fieldShape;
uniform vec2 windowRange; uniform vec3 channelColor; uniform float opacity; uniform bool inverted; uniform float magnitudeUm;
in vec2 paneWorld; out vec4 outputColor;
vec4 bsplineWeights(float f){ float f2=f*f; float f3=f2*f;
  return vec4((1.-f)*(1.-f)*(1.-f), 3.*f3-6.*f2+4., -3.*f3+3.*f2+3.*f+1., f3)/6.; }
vec2 displacement(vec2 p){ vec2 t=(p-fieldOrigin)*fieldInvSpacing; vec2 b=floor(t);
  vec4 wx=bsplineWeights(t.x-b.x); vec4 wy=bsplineWeights(t.y-b.y); ivec2 base=ivec2(b)-1; vec2 d=vec2(0.);
  for(int a=0;a<4;a++){ int i=base.y+a; if(i<0||i>=fieldShape.y) continue;
    for(int c=0;c<4;c++){ int j=base.x+c; if(j<0||j>=fieldShape.x) continue;
      d+=wy[a]*wx[c]*texelFetch(field,ivec2(j,i),0).rg; } }
  return d; }
bool locate(out ivec3 at, out vec2 d){
  vec3 phys=physOrigin+physH*paneWorld.x+physV*paneWorld.y; d=vec2(0.);
  if(hasField){ d=displacement(vec2(phys[fieldAxes.x],phys[fieldAxes.y]));
    phys[fieldAxes.x]+=d.x; phys[fieldAxes.y]+=d.y; }
  vec3 vox=voxLinear*phys+voxOffset; at=ivec3(floor(vox))-boxOrigin;
  return !(any(lessThan(at,ivec3(0)))||any(greaterThanEqual(at,boxSize))); }
void shade(float raw, vec2 d){ float span=max(abs(windowRange.y-windowRange.x),1e-20);
  float value=clamp((raw-windowRange.x)/span,0.,1.); if(inverted)value=1.-value;
  float alpha=value*opacity; vec3 color=channelColor*alpha;
  if(magnitudeUm>0.){ float m=clamp(length(d)/magnitudeUm,0.,1.);
    vec3 tint=m<.5?mix(vec3(.1,.25,1.),vec3(.1,.9,.3),m*2.):mix(vec3(.1,.9,.3),vec3(1.,.15,.1),m*2.-1.);
    color=color*.6+tint*.4; alpha=max(alpha,.4); }
  outputColor=vec4(color,alpha); }
"#;

fn fragment_source(float: bool) -> String {
    let (sampler, fetch) = if float {
        (
            "precision highp sampler3D; uniform highp sampler3D volume;",
            "float raw=texelFetch(volume,at,0).r; if(isnan(raw)||isinf(raw))discard;",
        )
    } else {
        (
            "precision highp usampler3D; uniform highp usampler3D volume;",
            "float raw=float(texelFetch(volume,at,0).r);",
        )
    };
    format!(
        "#version 300 es\nprecision highp float; precision highp int; {sampler}\n{WARP_FRAGMENT_COMMON}\nvoid main(){{ ivec3 at; vec2 d; if(!locate(at,d))discard; {fetch} shade(raw,d); }}\n"
    )
}

pub(super) struct WarpProgram {
    value: WebGlProgram,
    uniforms: std::collections::HashMap<&'static str, WebGlUniformLocation>,
}

const UNIFORMS: &[&str] = &[
    "cameraFrame",
    "viewport",
    "quadOrigin",
    "quadU",
    "quadV",
    "volume",
    "field",
    "physOrigin",
    "physH",
    "physV",
    "voxLinear",
    "voxOffset",
    "boxOrigin",
    "boxSize",
    "hasField",
    "fieldAxes",
    "fieldOrigin",
    "fieldInvSpacing",
    "fieldShape",
    "windowRange",
    "channelColor",
    "opacity",
    "inverted",
    "magnitudeUm",
];

impl WarpProgram {
    fn new(gl: &Gl, float: bool) -> Result<Self, String> {
        let vertex = compile(gl, Gl::VERTEX_SHADER, WARP_VERTEX)?;
        let fragment = compile(gl, Gl::FRAGMENT_SHADER, &fragment_source(float))?;
        let value = gl
            .create_program()
            .ok_or_else(|| "WebGL could not allocate the warp program".to_owned())?;
        gl.attach_shader(&value, &vertex);
        gl.attach_shader(&value, &fragment);
        gl.link_program(&value);
        if !gl
            .get_program_parameter(&value, Gl::LINK_STATUS)
            .as_bool()
            .unwrap_or(false)
        {
            return Err(gl
                .get_program_info_log(&value)
                .unwrap_or_else(|| "WebGL warp program link failed".to_owned()));
        }
        let uniforms = UNIFORMS
            .iter()
            .filter_map(|name| {
                gl.get_uniform_location(&value, name)
                    .map(|location| (*name, location))
            })
            .collect();
        Ok(Self { value, uniforms })
    }

    fn at(&self, name: &str) -> Option<&WebGlUniformLocation> {
        self.uniforms.get(name)
    }
}

pub(super) struct WarpPrograms {
    uint: WarpProgram,
    float: WarpProgram,
}

impl WarpPrograms {
    pub(super) fn new(gl: &Gl) -> Result<Self, String> {
        Ok(Self {
            uint: WarpProgram::new(gl, false)?,
            float: WarpProgram::new(gl, true)?,
        })
    }
}

pub(super) struct ResidentVolume {
    pub(super) value: WebGlTexture,
    pub(super) bytes: usize,
    pub(super) used: u64,
    pub(super) float: bool,
}

pub(super) struct ResidentField {
    value: WebGlTexture,
    pub(super) bytes: usize,
}

fn nearest_parameters(gl: &Gl, target: u32) {
    for parameter in [Gl::TEXTURE_MIN_FILTER, Gl::TEXTURE_MAG_FILTER] {
        gl.tex_parameteri(target, parameter, Gl::NEAREST as i32);
    }
    for parameter in [Gl::TEXTURE_WRAP_S, Gl::TEXTURE_WRAP_T] {
        gl.tex_parameteri(target, parameter, Gl::CLAMP_TO_EDGE as i32);
    }
    if target == Gl::TEXTURE_3D {
        gl.tex_parameteri(target, Gl::TEXTURE_WRAP_R, Gl::CLAMP_TO_EDGE as i32);
    }
    gl.tex_parameteri(target, Gl::TEXTURE_BASE_LEVEL, 0);
    gl.tex_parameteri(target, Gl::TEXTURE_MAX_LEVEL, 0);
}

/// Upload one warped tile's 3D sub-box.
pub(super) fn upload_volume(gl: &Gl, tile: &RawPlaneTile, clock: u64) -> Result<ResidentVolume, String> {
    let spec = tile.warp.as_ref().ok_or("tile is not warped")?;
    let [x, y, z] = spec.box_size.map(|value| value as i32);
    let crate::app::services::raw_plane_pipeline::RawTextureValues::Source(values) = &tile.values
    else {
        return Err("warped tile has no scalar values".into());
    };
    let texture = gl
        .create_texture()
        .ok_or_else(|| "WebGL could not allocate a warp volume texture".to_owned())?;
    gl.active_texture(Gl::TEXTURE0);
    gl.bind_texture(Gl::TEXTURE_3D, Some(&texture));
    nearest_parameters(gl, Gl::TEXTURE_3D);
    gl.pixel_storei(Gl::UNPACK_ALIGNMENT, 1);
    let expected = (x as usize) * (y as usize) * (z as usize);
    let (float, result) = match values.as_ref() {
        SourceChunkValues::U32(words) if words.len() == expected => (false, unsafe {
            let view = Uint32Array::view(words);
            gl.tex_image_3d_with_opt_array_buffer_view(
                Gl::TEXTURE_3D,
                0,
                Gl::R32UI as i32,
                x,
                y,
                z,
                0,
                Gl::RED_INTEGER,
                Gl::UNSIGNED_INT,
                Some(view.unchecked_ref::<Object>()),
            )
        }),
        SourceChunkValues::F32(words) if words.len() == expected => (true, unsafe {
            let view = Float32Array::view(words);
            gl.tex_image_3d_with_opt_array_buffer_view(
                Gl::TEXTURE_3D,
                0,
                Gl::R32F as i32,
                x,
                y,
                z,
                0,
                Gl::RED,
                Gl::FLOAT,
                Some(view.unchecked_ref::<Object>()),
            )
        }),
        _ => {
            gl.delete_texture(Some(&texture));
            return Err("warped tile values do not match their box".into());
        }
    };
    gl.bind_texture(Gl::TEXTURE_3D, None);
    if let Err(error) = result {
        gl.delete_texture(Some(&texture));
        return Err(js_error(error));
    }
    Ok(ResidentVolume {
        value: texture,
        bytes: expected * 4,
        used: clock,
        float,
    })
}

pub(super) fn upload_field(gl: &Gl, field: &RawWarpField) -> Result<ResidentField, String> {
    let texture = gl
        .create_texture()
        .ok_or_else(|| "WebGL could not allocate a control-grid texture".to_owned())?;
    gl.active_texture(Gl::TEXTURE1);
    gl.bind_texture(Gl::TEXTURE_2D, Some(&texture));
    nearest_parameters(gl, Gl::TEXTURE_2D);
    gl.pixel_storei(Gl::UNPACK_ALIGNMENT, 1);
    let result = unsafe {
        let view = Float32Array::view(&field.values);
        gl.tex_image_2d_with_i32_and_i32_and_i32_and_format_and_type_and_opt_array_buffer_view(
            Gl::TEXTURE_2D,
            0,
            Gl::RG32F as i32,
            field.shape[0] as i32,
            field.shape[1] as i32,
            0,
            Gl::RG,
            Gl::FLOAT,
            Some(view.unchecked_ref::<Object>()),
        )
    };
    gl.bind_texture(Gl::TEXTURE_2D, None);
    gl.active_texture(Gl::TEXTURE0);
    if let Err(error) = result {
        gl.delete_texture(Some(&texture));
        return Err(js_error(error));
    }
    Ok(ResidentField {
        value: texture,
        bytes: field.values.len() * 4,
    })
}

pub(super) fn delete_volume(gl: &Gl, volume: ResidentVolume) {
    gl.delete_texture(Some(&volume.value));
}

pub(super) fn delete_field(gl: &Gl, field: ResidentField) {
    gl.delete_texture(Some(&field.value));
}

/// Per-draw inputs of one warped tile.
pub(super) struct WarpDraw<'a> {
    pub(super) spec: &'a RawWarpSpec,
    pub(super) world_frame: [f64; 6],
    pub(super) window: [f32; 2],
    pub(super) color: [f32; 3],
    pub(super) opacity: f32,
    pub(super) inverted: bool,
}

/// Draw one warped box into the currently bound pane viewport.
pub(super) fn draw(
    gl: &Gl,
    programs: &WarpPrograms,
    volume: &ResidentVolume,
    field: Option<&ResidentField>,
    item: WarpDraw<'_>,
    camera: [f32; 6],
    extent: [u32; 2],
) {
    let program = if volume.float {
        &programs.float
    } else {
        &programs.uint
    };
    gl.use_program(Some(&program.value));
    gl.uniform_matrix3x2fv_with_f32_array(program.at("cameraFrame"), false, &camera);
    gl.uniform2f(program.at("viewport"), extent[0] as f32, extent[1] as f32);
    let frame = item.world_frame;
    gl.uniform2f(program.at("quadOrigin"), frame[0] as f32, frame[1] as f32);
    gl.uniform2f(program.at("quadU"), frame[2] as f32, frame[3] as f32);
    gl.uniform2f(program.at("quadV"), frame[4] as f32, frame[5] as f32);
    let spec = item.spec;
    let v3 = |name: &str, value: [f64; 3]| {
        gl.uniform3f(
            program.at(name),
            value[0] as f32,
            value[1] as f32,
            value[2] as f32,
        );
    };
    v3("physOrigin", spec.phys_origin);
    v3("physH", spec.phys_h);
    v3("physV", spec.phys_v);
    v3("voxOffset", spec.vox_offset);
    // GLSL matrices are column-major.
    let linear = spec.vox_linear;
    let columns = [
        linear[0][0] as f32,
        linear[1][0] as f32,
        linear[2][0] as f32,
        linear[0][1] as f32,
        linear[1][1] as f32,
        linear[2][1] as f32,
        linear[0][2] as f32,
        linear[1][2] as f32,
        linear[2][2] as f32,
    ];
    gl.uniform_matrix3fv_with_f32_array(program.at("voxLinear"), false, &columns);
    gl.uniform3i(
        program.at("boxOrigin"),
        spec.box_origin[0] as i32,
        spec.box_origin[1] as i32,
        spec.box_origin[2] as i32,
    );
    gl.uniform3i(
        program.at("boxSize"),
        spec.box_size[0] as i32,
        spec.box_size[1] as i32,
        spec.box_size[2] as i32,
    );
    gl.uniform2f(program.at("windowRange"), item.window[0], item.window[1]);
    gl.uniform3f(
        program.at("channelColor"),
        item.color[0],
        item.color[1],
        item.color[2],
    );
    gl.uniform1f(program.at("opacity"), item.opacity);
    gl.uniform1i(program.at("inverted"), i32::from(item.inverted));
    gl.uniform1f(program.at("magnitudeUm"), spec.magnitude_um);
    gl.active_texture(Gl::TEXTURE0);
    gl.bind_texture(Gl::TEXTURE_3D, Some(&volume.value));
    gl.uniform1i(program.at("volume"), 0);
    gl.active_texture(Gl::TEXTURE1);
    match (spec.field.as_deref(), field) {
        (Some(values), Some(resident)) => {
            gl.bind_texture(Gl::TEXTURE_2D, Some(&resident.value));
            gl.uniform1i(program.at("hasField"), 1);
            gl.uniform2i(
                program.at("fieldAxes"),
                values.axes[0] as i32,
                values.axes[1] as i32,
            );
            gl.uniform2f(
                program.at("fieldOrigin"),
                values.origin[0] as f32,
                values.origin[1] as f32,
            );
            gl.uniform2f(
                program.at("fieldInvSpacing"),
                (1.0 / values.spacing[0]) as f32,
                (1.0 / values.spacing[1]) as f32,
            );
            gl.uniform2i(
                program.at("fieldShape"),
                values.shape[0] as i32,
                values.shape[1] as i32,
            );
        }
        _ => {
            gl.bind_texture(Gl::TEXTURE_2D, None);
            gl.uniform1i(program.at("hasField"), 0);
        }
    }
    gl.uniform1i(program.at("field"), 1);
    gl.bind_vertex_array(None);
    gl.draw_arrays(Gl::TRIANGLE_STRIP, 0, 4);
    gl.bind_texture(Gl::TEXTURE_2D, None);
    gl.active_texture(Gl::TEXTURE0);
    gl.bind_texture(Gl::TEXTURE_3D, None);
}

pub(super) fn field_key(spec: &RawWarpSpec) -> Option<&str> {
    spec.field.as_ref().map(|field| field.key.as_str())
}

pub(super) fn field_of(spec: &RawWarpSpec) -> Option<&Arc<RawWarpField>> {
    spec.field.as_ref()
}

fn compile(gl: &Gl, kind: u32, source: &str) -> Result<web_sys::WebGlShader, String> {
    let shader = gl
        .create_shader(kind)
        .ok_or_else(|| "WebGL could not allocate a shader".to_owned())?;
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
            .unwrap_or_else(|| "WebGL warp shader compilation failed".to_owned()))
    }
}

fn js_error(error: JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| format!("browser graphics error: {error:?}"))
}
