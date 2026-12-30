//! GPU evaluation of B-spline displaced image layers in retained 2D panes.
//!
//! Each warped tile is one 3D source sub-box (`TEXTURE_3D`, R32UI or R32F) plus a conservative
//! pane-space quad. The fragment shader maps its pane point to the layer's physical frame,
//! adds the cubic B-spline displacement read from small RGB32F control-grid 3D textures (one per
//! summed grid level; two- or three-axis fields), maps the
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
precision highp int;
uniform mat3x2 cameraFrame; uniform vec2 viewport;
// Per box instance: its conservative pane quad, its first level voxel and its slot in the bank.
layout(location=0) in vec2 quadOrigin; layout(location=1) in vec2 quadU; layout(location=2) in vec2 quadV;
layout(location=3) in ivec4 boxSlot;
const vec2 points[4] = vec2[4](vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
out vec2 paneWorld; flat out ivec4 box;
void main(){ vec2 p=points[gl_VertexID]; vec2 w=quadOrigin+quadU*p.x+quadV*p.y; paneWorld=w; box=boxSlot;
  vec2 pixel=cameraFrame[0]+cameraFrame[1]*w.x+cameraFrame[2]*w.y;
  gl_Position=vec4(pixel.x/viewport.x*2.-1.,1.-pixel.y/viewport.y*2.,0.,1.); }
"#;

const WARP_FRAGMENT_COMMON: &str = r#"
uniform highp sampler3D field0; uniform highp sampler3D field1; uniform highp sampler3D field2; uniform highp sampler3D field3;
uniform highp sampler3D field4; uniform highp sampler3D field5; uniform highp sampler3D field6; uniform highp sampler3D field7;
uniform vec3 physOrigin; uniform vec3 physH; uniform vec3 physV;
uniform mat3 voxLinear; uniform vec3 voxOffset; uniform ivec3 boxSize; flat in ivec4 box;
uniform bool hasField; uniform int fieldDims; uniform int fieldLevels; uniform ivec3 fieldAxes;
uniform int evalDims; uniform ivec3 evalAxes;
uniform vec3 fieldOrigin[8]; uniform vec3 fieldInvSpacing[8]; uniform ivec3 fieldShape[8];
uniform vec2 windowRange; uniform vec3 channelColor; uniform float opacity; uniform bool inverted; uniform float magnitudeUm;
in vec2 paneWorld; out vec4 outputColor;
uniform mat3x2 cameraFrame; uniform vec2 viewport; uniform vec4 glViewport;
// Pane coordinates of this fragment from its window position and the pane camera, not from the
// interpolated quad corner: the result is then the same whichever box quad covers the pixel, so
// sample positions near a voxel boundary cannot flip with the planned box layout.
vec2 fragmentPaneWorld(){ vec2 local=(gl_FragCoord.xy-glViewport.xy)/glViewport.zw*viewport;
  vec2 pixel=vec2(local.x, viewport.y-local.y);
  mat2 m=mat2(cameraFrame[1],cameraFrame[2]); return inverse(m)*(pixel-cameraFrame[0]); }
vec4 bsplineWeights(float f){ float f2=f*f; float f3=f2*f;
  return vec4((1.-f)*(1.-f)*(1.-f), 3.*f3-6.*f2+4., -3.*f3+3.*f2+3.*f+1., f3)/6.; }
vec3 evalLevel(highp sampler3D tex, vec3 origin, vec3 invSpacing, ivec3 n, vec3 p){
  vec3 t=(p-origin)*invSpacing; vec3 b=floor(t);
  vec4 wx=bsplineWeights(t.x-b.x); vec4 wy=bsplineWeights(t.y-b.y);
  vec4 wz=evalDims==3?bsplineWeights(t.z-b.z):vec4(1.,0.,0.,0.);
  ivec3 base=ivec3(b)-1; if(evalDims!=3) base.z=0; int zTaps=evalDims==3?4:1; vec3 d=vec3(0.);
  for(int e=0;e<4;e++){ if(e>=zTaps) break; int k=base.z+e; if(k<0||k>=n.z) continue;
    for(int a=0;a<4;a++){ int i=base.y+a; if(i<0||i>=n.y) continue;
      for(int c=0;c<4;c++){ int j=base.x+c; if(j<0||j>=n.x) continue;
        d+=wz[e]*wy[a]*wx[c]*texelFetch(tex,ivec3(j,i,k),0).rgb; } } }
  return d; }
vec3 displacement(vec3 p){
  vec3 d=evalLevel(field0,fieldOrigin[0],fieldInvSpacing[0],fieldShape[0],p);
  if(fieldLevels>1) d+=evalLevel(field1,fieldOrigin[1],fieldInvSpacing[1],fieldShape[1],p);
  if(fieldLevels>2) d+=evalLevel(field2,fieldOrigin[2],fieldInvSpacing[2],fieldShape[2],p);
  if(fieldLevels>3) d+=evalLevel(field3,fieldOrigin[3],fieldInvSpacing[3],fieldShape[3],p);
  if(fieldLevels>4) d+=evalLevel(field4,fieldOrigin[4],fieldInvSpacing[4],fieldShape[4],p);
  if(fieldLevels>5) d+=evalLevel(field5,fieldOrigin[5],fieldInvSpacing[5],fieldShape[5],p);
  if(fieldLevels>6) d+=evalLevel(field6,fieldOrigin[6],fieldInvSpacing[6],fieldShape[6],p);
  if(fieldLevels>7) d+=evalLevel(field7,fieldOrigin[7],fieldInvSpacing[7],fieldShape[7],p);
  return d; }
// The displacement of this fragment: evaluated here, or (sampledField) read from the layer's
// per-pane pre-pass, which ran this same function at the same pixel centre.
uniform bool sampledField; uniform int prepass; uniform highp sampler2DArray displacementMap; uniform int displacementLayer;
vec3 fragmentDisplacement(vec3 phys){
  if(sampledField) return texelFetch(displacementMap, ivec3(ivec2(gl_FragCoord.xy-glViewport.xy), displacementLayer), 0).xyz;
  vec3 q=vec3(phys[evalAxes.x],phys[evalAxes.y],evalDims==3?phys[evalAxes.z]:0.);
  return displacement(q); }
bool locate(out ivec3 at, out vec3 d){
  vec2 pw=fragmentPaneWorld(); vec3 phys=physOrigin+physH*pw.x+physV*pw.y; d=vec3(0.);
  if(hasField){
    d=fragmentDisplacement(phys); phys[fieldAxes.x]+=d.x; phys[fieldAxes.y]+=d.y;
    if(fieldDims==3) phys[fieldAxes.z]+=d.z; }
  vec3 vox=voxLinear*phys+voxOffset; at=ivec3(floor(vox))-box.xyz;
  bool inside=!(any(lessThan(at,ivec3(0)))||any(greaterThanEqual(at,boxSize)));
  // Boxes of one class are stacked along z in their bank, one slot of boxSize.z each.
  at.z+=box.w*boxSize.z; return inside; }
void shade(float raw, vec3 d){ float span=max(abs(windowRange.y-windowRange.x),1e-20);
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
        "#version 300 es\nprecision highp float; precision highp int; {sampler}\n{WARP_FRAGMENT_COMMON}\nvoid main(){{ if(prepass==1){{ vec2 pw=fragmentPaneWorld(); outputColor=vec4(fragmentDisplacement(physOrigin+physH*pw.x+physV*pw.y),1.); return; }}
  ivec3 at; vec3 d; if(!locate(at,d))discard; {fetch} shade(raw,d); }}\n"
    )
}

const FIELD_SAMPLERS: [&str; MAX_FIELD_LEVELS] =
    ["field0", "field1", "field2", "field3", "field4", "field5", "field6", "field7"];

pub(super) struct WarpProgram {
    value: WebGlProgram,
    uniforms: std::collections::HashMap<&'static str, WebGlUniformLocation>,
}

const UNIFORMS: &[&str] = &[
    "cameraFrame",
    "viewport",
    "glViewport",
    "volume",
    "field0",
    "field1",
    "field2",
    "field3",
    "field4",
    "field5",
    "field6",
    "field7",
    "physOrigin",
    "physH",
    "physV",
    "voxLinear",
    "voxOffset",
    "boxSize",
    "hasField",
    "fieldDims",
    "fieldLevels",
    "fieldAxes",
    "evalDims",
    "evalAxes",
    "fieldOrigin",
    "fieldInvSpacing",
    "fieldShape",
    "windowRange",
    "channelColor",
    "opacity",
    "inverted",
    "magnitudeUm",
    "sampledField",
    "prepass",
    "displacementMap",
    "displacementLayer",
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

/// A resident warp box: one slot of a bank of same-shaped boxes.
#[derive(Clone)]
pub(super) struct ResidentVolume {
    pub(super) bank: u64,
    pub(super) slot: u32,
    pub(super) used: u64,
}

/// Texel format of a warp bank.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum WarpFormat {
    U16,
    U32,
    F32,
}

impl WarpFormat {
    fn texel_bytes(self) -> usize {
        match self {
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }

    fn gl(self) -> (u32, u32, u32) {
        match self {
            Self::U16 => (Gl::R16UI, Gl::RED_INTEGER, Gl::UNSIGNED_SHORT),
            Self::U32 => (Gl::R32UI, Gl::RED_INTEGER, Gl::UNSIGNED_INT),
            Self::F32 => (Gl::R32F, Gl::RED, Gl::FLOAT),
        }
    }

    pub(super) fn float(self) -> bool {
        self == Self::F32
    }
}

/// Boxes of one exact shape and format share banks: one 3D texture stacking `capacity` boxes
/// along z, so all of a layer's boxes in a bank draw as one instanced call.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct WarpClass {
    pub(super) size: [u32; 3],
    pub(super) format: WarpFormat,
}

impl WarpClass {
    pub(super) fn of(tile: &RawPlaneTile) -> Result<Self, String> {
        let spec = tile.warp.as_ref().ok_or("tile is not warped")?;
        let crate::app::services::raw_plane_pipeline::RawTextureValues::Source(values) = &tile.values
        else {
            return Err("warped tile has no scalar values".into());
        };
        let format = match values.as_ref() {
            SourceChunkValues::U16(_) => WarpFormat::U16,
            SourceChunkValues::U32(_) => WarpFormat::U32,
            SourceChunkValues::F32(_) => WarpFormat::F32,
            SourceChunkValues::U8(_) => return Err("8-bit warp boxes are not supported".into()),
        };
        Ok(Self { size: spec.box_size, format })
    }

    pub(super) fn slot_bytes(&self) -> usize {
        self.size.iter().map(|value| *value as usize).product::<usize>() * self.format.texel_bytes()
    }
}

pub(super) struct WarpBank {
    pub(super) texture: WebGlTexture,
    pub(super) class: WarpClass,
    pub(super) free: Vec<u32>,
    pub(super) live: u32,
    pub(super) bytes: usize,
}

impl WarpBank {
    pub(super) fn new(gl: &Gl, class: WarpClass, capacity: u32) -> Result<Self, String> {
        let [x, y, z] = class.size.map(|value| value as i32);
        let texture = gl
            .create_texture()
            .ok_or_else(|| "WebGL could not allocate a warp bank".to_owned())?;
        gl.active_texture(Gl::TEXTURE0);
        gl.bind_texture(Gl::TEXTURE_3D, Some(&texture));
        nearest_parameters(gl, Gl::TEXTURE_3D);
        let (internal, _, _) = class.format.gl();
        while gl.get_error() != Gl::NO_ERROR {}
        gl.tex_storage_3d(Gl::TEXTURE_3D, 1, internal, x, y, z * capacity as i32);
        let failed = gl.get_error() != Gl::NO_ERROR;
        gl.bind_texture(Gl::TEXTURE_3D, None);
        if failed {
            gl.delete_texture(Some(&texture));
            return Err(format!("WebGL refused a {:?} warp bank", class.format));
        }
        Ok(Self {
            texture,
            class,
            free: (0..capacity).rev().collect(),
            live: 0,
            bytes: class.slot_bytes() * capacity as usize,
        })
    }

    /// Upload one box into `slot` (values converted to the bank's format when they differ, e.g.
    /// 16-bit values in a 32-bit fallback bank).
    pub(super) fn upload(&self, gl: &Gl, slot: u32, tile: &RawPlaneTile) -> Result<(), String> {
        let crate::app::services::raw_plane_pipeline::RawTextureValues::Source(values) = &tile.values
        else {
            return Err("warped tile has no scalar values".into());
        };
        let [x, y, z] = self.class.size.map(|value| value as i32);
        let expected = (x * y * z) as usize;
        if values.len() != expected {
            return Err("warped tile values do not match their box".into());
        }
        let (_, format, kind) = self.class.format.gl();
        gl.active_texture(Gl::TEXTURE0);
        gl.bind_texture(Gl::TEXTURE_3D, Some(&self.texture));
        gl.pixel_storei(Gl::UNPACK_ALIGNMENT, 1);
        let upload = |view: &Object| {
            gl.tex_sub_image_3d_with_opt_array_buffer_view(
                Gl::TEXTURE_3D,
                0,
                0,
                0,
                z * slot as i32,
                x,
                y,
                z,
                format,
                kind,
                Some(view),
            )
        };
        let result = match (values.as_ref(), self.class.format) {
            (SourceChunkValues::U16(words), WarpFormat::U16) => unsafe {
                upload(js_sys::Uint16Array::view(words).unchecked_ref())
            },
            (SourceChunkValues::U16(words), WarpFormat::U32) => {
                let wide = words.iter().map(|&value| u32::from(value)).collect::<Vec<_>>();
                unsafe { upload(Uint32Array::view(&wide).unchecked_ref()) }
            }
            (SourceChunkValues::U32(words), WarpFormat::U32) => unsafe {
                upload(Uint32Array::view(words).unchecked_ref())
            },
            (SourceChunkValues::F32(words), WarpFormat::F32) => unsafe {
                upload(Float32Array::view(words).unchecked_ref())
            },
            _ => {
                gl.bind_texture(Gl::TEXTURE_3D, None);
                return Err("warped tile values do not match their bank format".into());
            }
        };
        gl.bind_texture(Gl::TEXTURE_3D, None);
        result.map_err(js_error)
    }

    pub(super) fn delete(self, gl: &Gl) {
        gl.delete_texture(Some(&self.texture));
    }
}

/// Largest number of summed control grids the warp shader evaluates.
/// Grids per field the warp shader sums (texture units 1..=8; the protocol admits as many).
pub(super) const MAX_FIELD_LEVELS: usize = 8;
const _: () = assert!(MAX_FIELD_LEVELS == newvolim_protocol::BSPLINE_MAX_GRIDS);

#[derive(Clone)]
pub(super) struct ResidentField {
    levels: Vec<WebGlTexture>,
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

pub(super) fn upload_field(
    gl: &Gl,
    field: &RawWarpField,
    max_3d_texture_size: u32,
) -> Result<ResidentField, String> {
    if field.levels.is_empty() || field.levels.len() > MAX_FIELD_LEVELS {
        return Err(format!("a displacement needs 1 to {MAX_FIELD_LEVELS} grid levels"));
    }
    if let Some(level) = field.levels.iter().find(|level| level.counts.iter().any(|n| *n > max_3d_texture_size)) {
        return Err(format!(
            "a displacement grid of {:?} knots exceeds this GPU's 3D texture limit of {max_3d_texture_size} per axis",
            level.counts
        ));
    }
    let mut levels = Vec::with_capacity(field.levels.len());
    let mut bytes = 0;
    for level in &field.levels {
        let texture = match gl.create_texture() {
            Some(texture) => texture,
            None => {
                levels.iter().for_each(|texture| gl.delete_texture(Some(texture)));
                return Err("WebGL could not allocate a control-grid texture".to_owned());
            }
        };
        gl.active_texture(Gl::TEXTURE1);
        gl.bind_texture(Gl::TEXTURE_3D, Some(&texture));
        nearest_parameters(gl, Gl::TEXTURE_3D);
        gl.pixel_storei(Gl::UNPACK_ALIGNMENT, 1);
        let result = unsafe {
            let view = Float32Array::view(&level.values);
            gl.tex_image_3d_with_opt_array_buffer_view(
                Gl::TEXTURE_3D,
                0,
                Gl::RGB32F as i32,
                level.counts[0] as i32,
                level.counts[1] as i32,
                level.counts[2] as i32,
                0,
                Gl::RGB,
                Gl::FLOAT,
                Some(view.unchecked_ref::<Object>()),
            )
        };
        gl.bind_texture(Gl::TEXTURE_3D, None);
        gl.active_texture(Gl::TEXTURE0);
        if let Err(error) = result {
            gl.delete_texture(Some(&texture));
            levels.iter().for_each(|texture| gl.delete_texture(Some(texture)));
            return Err(js_error(error));
        }
        bytes += level.values.len() * 4;
        levels.push(texture);
    }
    Ok(ResidentField { levels, bytes })
}

pub(super) fn delete_field(gl: &Gl, field: ResidentField) {
    for texture in &field.levels {
        gl.delete_texture(Some(texture));
    }
}

/// Per-draw inputs of one warped tile.
pub(super) struct WarpDraw<'a> {
    pub(super) spec: &'a RawWarpSpec,
    pub(super) window: [f32; 2],
    pub(super) color: [f32; 3],
    pub(super) opacity: f32,
    pub(super) inverted: bool,
}

/// Draw one warped box into the currently bound pane viewport.
/// State shared by consecutive warp draws of one pane: boxes of the same layer share the
/// program, camera, mapping, display style and field, so only the per-box values are set (each
/// WebGL call crosses the wasm/JS boundary; with many displaced instances a frame draws hundreds
/// of boxes). [`finish`] unbinds the textures once after the pane.
/// How a warp draw obtains its displacement.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum WarpMode {
    /// Evaluate the B-spline per fragment (no pre-pass available).
    Direct,
    /// Write this layer's displacement for every pane pixel into the bound float target.
    Prepass,
    /// Read the displacement written by the layer's pre-pass (layer of the array on unit 5).
    Sampled(i32),
}

/// Texture unit of the per-pane displacement map.
/// After the volume (unit 0) and the field levels (units 1..=8); WebGL2 guarantees 16 fragment
/// texture units.
pub(super) const DISPLACEMENT_UNIT: u32 = 1 + MAX_FIELD_LEVELS as u32;

#[derive(Default)]
pub(super) struct WarpDrawState {
    program: Option<bool>,
    mode: Option<(bool, i32, i32)>,
    camera: Option<([f32; 6], [u32; 2], [i32; 4])>,
    mapping: Option<[f64; 21]>,
    style: Option<([f32; 2], [f32; 3], f32, bool)>,
    field: Option<usize>,
    field_present: Option<bool>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    gl: &Gl,
    programs: &WarpPrograms,
    state: &mut WarpDrawState,
    bank: &WebGlTexture,
    float: bool,
    box_size: [u32; 3],
    field: Option<&ResidentField>,
    item: WarpDraw<'_>,
    instances: WarpInstances<'_>,
    camera: [f32; 6],
    extent: [u32; 2],
    gl_viewport: [i32; 4],
    mode: WarpMode,
) {
    let program = if float { &programs.float } else { &programs.uint };
    if state.program != Some(float) {
        gl.use_program(Some(&program.value));
        *state = WarpDrawState { program: Some(float), ..WarpDrawState::default() };
        gl.uniform1i(program.at("volume"), 0);
        for l in 0..MAX_FIELD_LEVELS {
            gl.uniform1i(program.at(FIELD_SAMPLERS[l]), 1 + l as i32);
        }
        gl.uniform1i(program.at("displacementMap"), DISPLACEMENT_UNIT as i32);
    }
    let layer = match mode {
        WarpMode::Sampled(layer) => layer,
        _ => -1,
    };
    let flags = (layer >= 0, i32::from(mode == WarpMode::Prepass), layer);
    if state.mode != Some(flags) {
        gl.uniform1i(program.at("sampledField"), i32::from(flags.0));
        gl.uniform1i(program.at("prepass"), flags.1);
        gl.uniform1i(program.at("displacementLayer"), layer.max(0));
        state.mode = Some(flags);
    }
    if state.camera != Some((camera, extent, gl_viewport)) {
        gl.uniform_matrix3x2fv_with_f32_array(program.at("cameraFrame"), false, &camera);
        gl.uniform2f(program.at("viewport"), extent[0] as f32, extent[1] as f32);
        let [x, y, w, h] = gl_viewport.map(|value| value as f32);
        gl.uniform4f(program.at("glViewport"), x, y, w.max(1.0), h.max(1.0));
        state.camera = Some((camera, extent, gl_viewport));
    }
    let spec = item.spec;
    let linear = spec.vox_linear;
    let mut mapping = [0.0_f64; 21];
    mapping[0..3].copy_from_slice(&spec.phys_origin);
    mapping[3..6].copy_from_slice(&spec.phys_h);
    mapping[6..9].copy_from_slice(&spec.phys_v);
    mapping[9..12].copy_from_slice(&spec.vox_offset);
    for row in 0..3 {
        mapping[12 + 3 * row..15 + 3 * row].copy_from_slice(&linear[row]);
    }
    if state.mapping != Some(mapping) {
        let v3 = |name: &str, value: [f64; 3]| {
            gl.uniform3f(program.at(name), value[0] as f32, value[1] as f32, value[2] as f32);
        };
        v3("physOrigin", spec.phys_origin);
        v3("physH", spec.phys_h);
        v3("physV", spec.phys_v);
        v3("voxOffset", spec.vox_offset);
        // GLSL matrices are column-major.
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
        state.mapping = Some(mapping);
    }
    gl.uniform3i(program.at("boxSize"), box_size[0] as i32, box_size[1] as i32, box_size[2] as i32);
    let style = (item.window, item.color, item.opacity, item.inverted);
    if state.style != Some(style) {
        gl.uniform2f(program.at("windowRange"), item.window[0], item.window[1]);
        gl.uniform3f(program.at("channelColor"), item.color[0], item.color[1], item.color[2]);
        gl.uniform1f(program.at("opacity"), item.opacity);
        gl.uniform1i(program.at("inverted"), i32::from(item.inverted));
        state.style = Some(style);
    }
    gl.uniform1f(program.at("magnitudeUm"), spec.magnitude_um);
    gl.active_texture(Gl::TEXTURE0);
    gl.bind_texture(Gl::TEXTURE_3D, Some(bank));
    // Field levels on units 1..=4. Every sampler gets a 3D float texture bound (the first
    // level's when a level is absent): a sampler left on unit 0 would alias the volume sampler.
    let resident = match (spec.field.as_deref(), field) {
        (Some(values), Some(resident)) if !resident.levels.is_empty() => Some((values, resident)),
        _ => None,
    };
    let identity = resident.map(|(values, resident)| {
        (std::sync::Arc::as_ptr(spec.field.as_ref().expect("field present")) as usize)
            ^ (resident as *const ResidentField as usize).rotate_left(17)
            ^ (values.eval_axes.len() << 1)
    });
    if state.field_present != Some(resident.is_some()) || state.field != identity {
        match resident {
            Some((values, resident)) => {
                gl.uniform1i(program.at("hasField"), 1);
                gl.uniform1i(program.at("fieldDims"), values.axes.len() as i32);
                gl.uniform1i(program.at("fieldLevels"), resident.levels.len() as i32);
                let axis = |d: usize| values.axes.get(d).copied().unwrap_or(0) as i32;
                gl.uniform3i(program.at("fieldAxes"), axis(0), axis(1), axis(2));
                let eval = |d: usize| values.eval_axes.get(d).copied().unwrap_or(0) as i32;
                gl.uniform1i(program.at("evalDims"), values.eval_axes.len() as i32);
                gl.uniform3i(program.at("evalAxes"), eval(0), eval(1), eval(2));
                let mut origin = [0.0_f32; 3 * MAX_FIELD_LEVELS];
                let mut inverse = [0.0_f32; 3 * MAX_FIELD_LEVELS];
                let mut shape = [0_i32; 3 * MAX_FIELD_LEVELS];
                for (l, level) in values.levels.iter().enumerate().take(MAX_FIELD_LEVELS) {
                    for d in 0..3 {
                        origin[3 * l + d] = level.origin[d] as f32;
                        inverse[3 * l + d] = (1.0 / level.spacing[d]) as f32;
                        shape[3 * l + d] = level.counts[d] as i32;
                    }
                }
                gl.uniform3fv_with_f32_array(program.at("fieldOrigin"), &origin);
                gl.uniform3fv_with_f32_array(program.at("fieldInvSpacing"), &inverse);
                gl.uniform3iv_with_i32_array(program.at("fieldShape"), &shape);
            }
            None => gl.uniform1i(program.at("hasField"), 0),
        }
        for l in 0..MAX_FIELD_LEVELS {
            gl.active_texture(Gl::TEXTURE1 + l as u32);
            let texture = resident.and_then(|(_, resident)| resident.levels.get(l).or(resident.levels.first()));
            gl.bind_texture(Gl::TEXTURE_3D, texture);
        }
        gl.active_texture(Gl::TEXTURE0);
        state.field_present = Some(resident.is_some());
        state.field = identity;
    }
    match instances {
        WarpInstances::Single { frame, box_slot } => {
            // One quad from the generic (non-array) attribute values.
            gl.bind_vertex_array(None);
            for location in 0..4 {
                gl.disable_vertex_attrib_array(location);
            }
            gl.vertex_attrib2f(0, frame[0] as f32, frame[1] as f32);
            gl.vertex_attrib2f(1, frame[2] as f32, frame[3] as f32);
            gl.vertex_attrib2f(2, frame[4] as f32, frame[5] as f32);
            gl.vertex_attrib_i4i(3, box_slot[0], box_slot[1], box_slot[2], box_slot[3]);
            gl.draw_arrays(Gl::TRIANGLE_STRIP, 0, 4);
        }
        WarpInstances::Batch(batch) => {
            gl.bind_vertex_array(Some(&batch.vertex_array));
            gl.draw_arrays_instanced(Gl::TRIANGLE_STRIP, 0, 4, batch.count);
            gl.bind_vertex_array(None);
        }
    }
}

/// The box instances of one warp draw.
pub(super) enum WarpInstances<'a> {
    /// One quad (the displacement pre-pass covering the pane).
    Single { frame: [f64; 6], box_slot: [i32; 4] },
    /// Every box of one layer that lives in one bank.
    Batch(&'a WarpBatch),
}

/// Per-instance vertex data of a layer's boxes in one bank: quad frames (6 floats) and
/// `[origin x, y, z, slot]` (4 ints).
pub(super) struct WarpBatch {
    vertex_array: web_sys::WebGlVertexArrayObject,
    frames: web_sys::WebGlBuffer,
    boxes: web_sys::WebGlBuffer,
    count: i32,
}

impl WarpBatch {
    pub(super) fn new(gl: &Gl, frames: &[[f64; 6]], boxes: &[[i32; 4]]) -> Result<Self, String> {
        let vertex_array = gl
            .create_vertex_array()
            .ok_or_else(|| "WebGL could not allocate a warp batch".to_owned())?;
        let frame_values = frames.iter().flatten().map(|value| *value as f32).collect::<Vec<_>>();
        let box_values = boxes.iter().flatten().copied().collect::<Vec<_>>();
        let (Some(frame_buffer), Some(box_buffer)) = (gl.create_buffer(), gl.create_buffer()) else {
            gl.delete_vertex_array(Some(&vertex_array));
            return Err("WebGL could not allocate warp batch buffers".into());
        };
        gl.bind_vertex_array(Some(&vertex_array));
        gl.bind_buffer(Gl::ARRAY_BUFFER, Some(&frame_buffer));
        unsafe {
            let view = Float32Array::view(&frame_values);
            gl.buffer_data_with_array_buffer_view(Gl::ARRAY_BUFFER, &view, Gl::STATIC_DRAW);
        }
        for location in 0..3_u32 {
            gl.enable_vertex_attrib_array(location);
            gl.vertex_attrib_pointer_with_i32(location, 2, Gl::FLOAT, false, 24, 8 * location as i32);
            gl.vertex_attrib_divisor(location, 1);
        }
        gl.bind_buffer(Gl::ARRAY_BUFFER, Some(&box_buffer));
        unsafe {
            let view = js_sys::Int32Array::view(&box_values);
            gl.buffer_data_with_array_buffer_view(Gl::ARRAY_BUFFER, &view, Gl::STATIC_DRAW);
        }
        gl.enable_vertex_attrib_array(3);
        gl.vertex_attrib_i_pointer_with_i32(3, 4, Gl::INT, 16, 0);
        gl.vertex_attrib_divisor(3, 1);
        gl.bind_vertex_array(None);
        gl.bind_buffer(Gl::ARRAY_BUFFER, None);
        Ok(Self { vertex_array, frames: frame_buffer, boxes: box_buffer, count: boxes.len() as i32 })
    }

    pub(super) fn delete(self, gl: &Gl) {
        gl.delete_vertex_array(Some(&self.vertex_array));
        gl.delete_buffer(Some(&self.frames));
        gl.delete_buffer(Some(&self.boxes));
    }

    pub(super) fn bytes(&self) -> usize {
        self.count as usize * 40
    }
}

/// Unbind the warp textures after a pane's warp draws.
pub(super) fn finish(gl: &Gl, state: &WarpDrawState) {
    if state.program.is_none() {
        return;
    }
    for l in 0..MAX_FIELD_LEVELS {
        gl.active_texture(Gl::TEXTURE1 + l as u32);
        gl.bind_texture(Gl::TEXTURE_3D, None);
    }
    gl.active_texture(Gl::TEXTURE0 + DISPLACEMENT_UNIT);
    gl.bind_texture(Gl::TEXTURE_2D_ARRAY, None);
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

/// Float render targets holding each displaced layer's displacement for every pixel of a pane
/// (one array layer per layer group). All of a pane's pre-passes render in one framebuffer
/// binding: switching between the canvas and an offscreen target per layer was expensive.
pub(super) struct DisplacementTarget {
    framebuffer: web_sys::WebGlFramebuffer,
    texture: WebGlTexture,
    size: [i32; 3],
}

impl DisplacementTarget {
    /// A target of at least `size` pixels and `layers` layers, shared by every pane (each pane
    /// renders into its own `[0, size)` corner). Reallocating per pane size re-validated the
    /// framebuffer every frame, which stalls.
    pub(super) fn ensure(gl: &Gl, current: Option<Self>, size: [i32; 2], layers: i32) -> Result<Self, String> {
        let mut size = size;
        if let Some(target) = current {
            if target.size[0] >= size[0] && target.size[1] >= size[1] && target.size[2] >= layers {
                return Ok(target);
            }
            size = [size[0].max(target.size[0]), size[1].max(target.size[1])];
            target.delete(gl);
        }
        // Grow in steps so adding a displaced instance does not reallocate every time.
        let capacity = (layers.max(1) as u32).next_power_of_two() as i32;
        let texture = gl
            .create_texture()
            .ok_or_else(|| "WebGL could not allocate a displacement target".to_owned())?;
        gl.active_texture(Gl::TEXTURE0 + DISPLACEMENT_UNIT);
        gl.bind_texture(Gl::TEXTURE_2D_ARRAY, Some(&texture));
        nearest_parameters(gl, Gl::TEXTURE_2D_ARRAY);
        gl.tex_storage_3d(Gl::TEXTURE_2D_ARRAY, 1, Gl::RGBA32F, size[0].max(1), size[1].max(1), capacity);
        gl.bind_texture(Gl::TEXTURE_2D_ARRAY, None);
        gl.active_texture(Gl::TEXTURE0);
        let framebuffer = gl
            .create_framebuffer()
            .ok_or_else(|| "WebGL could not allocate a displacement framebuffer".to_owned())?;
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&framebuffer));
        gl.framebuffer_texture_layer(Gl::FRAMEBUFFER, Gl::COLOR_ATTACHMENT0, Some(&texture), 0, 0);
        let complete = gl.check_framebuffer_status(Gl::FRAMEBUFFER) == Gl::FRAMEBUFFER_COMPLETE;
        gl.bind_framebuffer(Gl::FRAMEBUFFER, None);
        let target = Self { framebuffer, texture, size: [size[0], size[1], capacity] };
        if !complete {
            target.delete(gl);
            return Err("float displacement target is not renderable".into());
        }
        Ok(target)
    }

    pub(super) fn delete(self, gl: &Gl) {
        gl.delete_framebuffer(Some(&self.framebuffer));
        gl.delete_texture(Some(&self.texture));
    }

    /// Render into the `size` corner of this target (no blending or scissor).
    pub(super) fn begin(&self, gl: &Gl, size: [i32; 2]) {
        gl.active_texture(Gl::TEXTURE0 + DISPLACEMENT_UNIT);
        gl.bind_texture(Gl::TEXTURE_2D_ARRAY, None);
        gl.active_texture(Gl::TEXTURE0);
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&self.framebuffer));
        gl.viewport(0, 0, size[0], size[1]);
        gl.disable(Gl::SCISSOR_TEST);
        gl.disable(Gl::BLEND);
    }

    /// Direct the following pre-pass into array layer `layer`.
    pub(super) fn layer(&self, gl: &Gl, layer: i32) {
        gl.framebuffer_texture_layer(Gl::FRAMEBUFFER, Gl::COLOR_ATTACHMENT0, Some(&self.texture), 0, layer);
    }

    /// Back to the canvas pane (`gl_viewport`), with its scissor and blending, and bind this
    /// target for sampling.
    pub(super) fn end(&self, gl: &Gl, gl_viewport: [i32; 4]) {
        gl.bind_framebuffer(Gl::FRAMEBUFFER, None);
        let [x, y, w, h] = gl_viewport;
        gl.viewport(x, y, w, h);
        gl.enable(Gl::SCISSOR_TEST);
        gl.scissor(x, y, w, h);
        gl.enable(Gl::BLEND);
        gl.blend_equation(Gl::FUNC_ADD);
        gl.blend_func(Gl::ONE, Gl::ONE_MINUS_SRC_ALPHA);
        gl.active_texture(Gl::TEXTURE0 + DISPLACEMENT_UNIT);
        gl.bind_texture(Gl::TEXTURE_2D_ARRAY, Some(&self.texture));
        gl.active_texture(Gl::TEXTURE0);
    }
}

/// World-space quad covering the whole pane (for the pre-pass): the inverse of the pane camera
/// applied to the pixel rectangle `[0, extent]`, grown slightly so no edge pixel is missed.
pub(super) fn pane_world_frame(camera: [f32; 6], extent: [u32; 2]) -> Option<[f64; 6]> {
    let c = camera.map(f64::from);
    let determinant = c[2] * c[5] - c[4] * c[3];
    if !determinant.is_finite() || determinant.abs() < 1e-20 {
        return None;
    }
    let inverse = |pixel: [f64; 2]| {
        let p = [pixel[0] - c[0], pixel[1] - c[1]];
        [
            (c[5] * p[0] - c[4] * p[1]) / determinant,
            (-c[3] * p[0] + c[2] * p[1]) / determinant,
        ]
    };
    let [w, h] = extent.map(f64::from);
    let (lo, hi) = (-0.02, 1.02);
    let origin = inverse([lo * w, lo * h]);
    let u = inverse([hi * w, lo * h]);
    let v = inverse([lo * w, hi * h]);
    Some([origin[0], origin[1], u[0] - origin[0], u[1] - origin[1], v[0] - origin[0], v[1] - origin[1]])
}
