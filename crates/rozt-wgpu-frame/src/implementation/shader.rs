pub(super) const SHADER: &str = r#"
@group(0) @binding(0) var<storage, read_write> output: array<u32>;
@group(0) @binding(1) var<storage, read> page_table: array<u32>;
@group(0) @binding(2) var<storage, read> page0: array<u32>;
@group(0) @binding(3) var<storage, read> page1: array<u32>;
@group(0) @binding(4) var<storage, read> page2: array<u32>;
@group(0) @binding(5) var<storage, read> page3: array<u32>;
struct Frame {
  width: u32, height: u32, depth: u32,
  frame_width: u32, frame_height: u32, axis: u32,
  ray_step_bits: u32, ray_mode: u32,
  annotation_count: u32, channel_count: u32, _pad0: u32, _pad1: u32,
  channels: array<Channel, 4>,
}
struct Channel {
  window_start: f32, window_end: f32, opacity: f32, page_table_offset: u32,
  red: f32, green: f32, blue: f32, inverted: u32,
}
@group(0) @binding(6) var<uniform> frame: Frame;
@group(0) @binding(7) var<storage, read_write> ray_distance: array<u32>;
// First-opacity ray distance as f32 bits; a ray with no opaque sample writes NO_HIT_BITS, the
// f32::INFINITY pattern the host reads as "no hit". The shader itself never forms a float
// infinity: Tint rejects a constant-evaluated one and WGSL lets implementations assume none at
// runtime. Inside the shader a miss is the finite NO_HIT distance; covering annotations always
// draw over a miss.
const NO_HIT_BITS: u32 = 0x7f800000u;
const NO_HIT: f32 = 3.0e38;
// Thirteen u32 words per projected primitive: kind, stable ID, packed sRGB colour, radius,
// then three screen-space XY/ray-distance vertices. This exporter preserves the stable ID in
// the common packet even though it has no picking attachment of its own.
// First come thirteen-word projected annotations; when ray_mode is set, they are immediately
// followed by origin XYZ and normalized direction XYZ pairs for every physical pixel.
@group(0) @binding(8) var<storage, read> packet: array<u32>;
fn sample(location: u32) -> u32 {
  let page = location >> 20u; let offset = location & 0x000fffffu;
  if (page == 0u) { return page0[offset]; }
  if (page == 1u) { return page1[offset]; }
  if (page == 2u) { return page2[offset]; }
  if (page == 3u) { return page3[offset]; }
  return 0u;
}
fn srgb_to_linear(value: f32) -> f32 {
  if (value <= 0.04045) { return value / 12.92; }
  return pow((value + 0.055) / 1.055, 2.4);
}
fn cross2(a: vec2f, b: vec2f, point: vec2f) -> f32 {
  return (point.x - a.x) * (b.y - a.y) - (point.y - a.y) * (b.x - a.x);
}
struct AnnotationHit { covered: bool, ray_distance: f32, colour: vec3f }
fn annotation_hit(base: u32, pixel: vec2f) -> AnnotationHit {
  let kind = packet[base];
  let packed_colour = packet[base + 2u];
  let encoded_colour = vec3f(
    f32((packed_colour >> 16u) & 255u) / 255.0,
    f32((packed_colour >> 8u) & 255u) / 255.0,
    f32(packed_colour & 255u) / 255.0,
  );
  let colour = vec3f(
    srgb_to_linear(encoded_colour.r), srgb_to_linear(encoded_colour.g), srgb_to_linear(encoded_colour.b),
  );
  let radius = bitcast<f32>(packet[base + 3u]);
  let a = vec2f(bitcast<f32>(packet[base + 4u]), bitcast<f32>(packet[base + 5u]));
  let ad = bitcast<f32>(packet[base + 6u]);
  if (kind == 1u) { return AnnotationHit(distance(pixel, a) <= radius, ad, colour); }
  let b = vec2f(bitcast<f32>(packet[base + 7u]), bitcast<f32>(packet[base + 8u]));
  let bd = bitcast<f32>(packet[base + 9u]);
  if (kind == 2u) {
    let ab = b - a;
    let length_squared = dot(ab, ab);
    if (length_squared == 0.0) { return AnnotationHit(distance(pixel, a) <= radius, ad, colour); }
    let t = clamp(dot(pixel - a, ab) / length_squared, 0.0, 1.0);
    return AnnotationHit(distance(pixel, a + t * ab) <= radius, mix(ad, bd, t), colour);
  }
  if (kind == 3u) {
    let c = vec2f(bitcast<f32>(packet[base + 10u]), bitcast<f32>(packet[base + 11u]));
    let cd = bitcast<f32>(packet[base + 12u]);
    let ab = cross2(a, b, pixel); let bc = cross2(b, c, pixel); let ca = cross2(c, a, pixel);
    let covered = (ab >= 0.0 && bc >= 0.0 && ca >= 0.0) || (ab <= 0.0 && bc <= 0.0 && ca <= 0.0);
    let denominator = cross2(a, b, c);
    if (abs(denominator) <= 0.000001) { return AnnotationHit(false, 0.0, colour); }
    let b_weight = cross2(a, pixel, c) / denominator;
    let c_weight = cross2(a, b, pixel) / denominator;
    return AnnotationHit(covered, ad + b_weight * (bd - ad) + c_weight * (cd - ad), colour);
  }
  return AnnotationHit(false, 0.0, colour);
}
fn slab_interval(origin: f32, direction: f32, lower: f32, upper: f32) -> vec2f {
  if (abs(direction) < 0.0000001) {
    if (origin < lower || origin > upper) { return vec2f(1.0, -1.0); }
    return vec2f(-1e30, 1e30);
  }
  let first = (lower - origin) / direction;
  let second = (upper - origin) / direction;
  return vec2f(min(first, second), max(first, second));
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) gid: vec3u) {
  if (gid.x >= frame.frame_width || gid.y >= frame.frame_height) { return; }
  var opacity = 0.0;
  var colour = vec3f(0.0);
  var ray_length = frame.depth;
  if (frame.axis == 1u) { ray_length = frame.height; }
  if (frame.axis == 2u) { ray_length = frame.width; }
  let output_index = gid.x + frame.frame_width * gid.y;
  var camera_origin = vec3f(0.0);
  var camera_direction = vec3f(0.0, 0.0, 1.0);
  var camera_entry = 0.0;
  var camera_exit = 0.0;
  if (frame.ray_mode == 1u) {
    let base = frame.annotation_count * 13u + output_index * 6u;
    camera_origin = vec3f(bitcast<f32>(packet[base]), bitcast<f32>(packet[base + 1u]), bitcast<f32>(packet[base + 2u]));
    camera_direction = vec3f(bitcast<f32>(packet[base + 3u]), bitcast<f32>(packet[base + 4u]), bitcast<f32>(packet[base + 5u]));
    // Voxel-centred box: voxel i occupies [i - 0.5, i + 0.5), matching NGFF, Palace and the
    // annotation placement convention.
    let x_interval = slab_interval(camera_origin.x, camera_direction.x, -0.5, f32(frame.width) - 0.5);
    let y_interval = slab_interval(camera_origin.y, camera_direction.y, -0.5, f32(frame.height) - 0.5);
    let z_interval = slab_interval(camera_origin.z, camera_direction.z, -0.5, f32(frame.depth) - 0.5);
    camera_entry = max(0.0, max(x_interval.x, max(y_interval.x, z_interval.x)));
    camera_exit = min(x_interval.y, min(y_interval.y, z_interval.y));
    if (camera_exit > camera_entry) {
      ray_length = u32(ceil((camera_exit - camera_entry) / 0.5));
    } else {
      ray_length = 0u;
    }
  }
  var first_distance = NO_HIT;
  for (var ray = 0u; ray < ray_length; ray = ray + 1u) {
    var x = 0u; var y = 0u; var z = 0u;
    var travelled = (f32(ray) + 0.5) * bitcast<f32>(frame.ray_step_bits);
    if (frame.ray_mode == 1u) {
      travelled = camera_entry + (f32(ray) + 0.5) * 0.5;
      if (travelled >= camera_exit) { break; }
      let position = camera_origin + camera_direction * travelled;
      x = u32(clamp(floor(position.x + 0.5), 0.0, f32(frame.width - 1u)));
      y = u32(clamp(floor(position.y + 0.5), 0.0, f32(frame.height - 1u)));
      z = u32(clamp(floor(position.z + 0.5), 0.0, f32(frame.depth - 1u)));
    } else {
      if (frame.axis == 0u) { x = gid.x; y = gid.y; z = ray; }
      if (frame.axis == 1u) { x = gid.x; y = ray; z = gid.y; }
      if (frame.axis == 2u) { x = ray; y = gid.x; z = gid.y; }
    }
    let index = x + frame.width * (y + frame.height * z);
    var sample_colour = vec3f(0.0);
    var sample_opacity = 0.0;
    for (var channel_index = 0u; channel_index < frame.channel_count; channel_index = channel_index + 1u) {
      let channel = frame.channels[channel_index];
      let sample_value = f32(sample(page_table[channel.page_table_offset + index]));
      var intensity = 0.0;
      if (channel.window_start == channel.window_end) {
        intensity = select(0.0, 1.0, sample_value >= channel.window_end);
      } else {
        intensity = clamp(
          (sample_value - channel.window_start) / (channel.window_end - channel.window_start),
          0.0,
          1.0,
        );
      }
      if (channel.inverted != 0u) { intensity = 1.0 - intensity; }
      let channel_alpha = intensity * channel.opacity;
      sample_colour = sample_colour + vec3f(channel.red, channel.green, channel.blue) * channel_alpha;
      sample_opacity = min(1.0, sample_opacity + channel_alpha);
    }
    let alpha = sample_opacity * 0.06;
    colour = colour + (1.0 - opacity) * sample_colour * 0.06;
    opacity = opacity + (1.0 - opacity) * alpha;
    if (opacity >= 0.01 && first_distance == NO_HIT) {
      first_distance = travelled;
    }
  }
  // The first-opacity attachment carries physical ray units, so this comparison remains valid
  // for anisotropic datasets and projected slanted primitives.
  for (var primitive = 0u; primitive < frame.annotation_count; primitive = primitive + 1u) {
    let hit = annotation_hit(primitive * 13u, vec2f(f32(gid.x), f32(gid.y)));
    if (hit.covered && (first_distance == NO_HIT || hit.ray_distance <= first_distance)) {
      let alpha = 1.0 - f32(packet[primitive * 13u + 2u] >> 24u) / 255.0;
      colour = hit.colour * alpha + colour * (1.0-alpha);
      opacity = alpha + opacity * (1.0-alpha);
    }
  }
  ray_distance[output_index] = select(bitcast<u32>(first_distance), NO_HIT_BITS, first_distance == NO_HIT);
  let packed_index = output_index * 2u;
  output[packed_index] = pack2x16float(colour.rg);
  output[packed_index + 1u] = pack2x16float(vec2f(colour.b, opacity));
}
"#;

/// Bounded world-space scene raymarch shader. The host-side `PortableSceneGpuPacket` is laid out
/// directly as its `Scene` uniform, page table, and eight-word ray records.
pub(super) const SCENE_SHADER: &str = r#"
@group(0) @binding(0) var<storage, read_write> output: array<u32>;
@group(0) @binding(1) var<storage, read> page_table: array<u32>;
@group(0) @binding(2) var<storage, read> page0: array<u32>;
@group(0) @binding(3) var<storage, read> page1: array<u32>;
@group(0) @binding(4) var<storage, read> page2: array<u32>;
@group(0) @binding(5) var<storage, read> page3: array<u32>;
struct Layer {
  width: u32, height: u32, depth: u32, channel_count: u32,
  origin_x: u32, origin_y: u32, origin_z: u32, channel_offset: u32,
  scale_x: f32, scale_y: f32, scale_z: f32,
  translation_x: f32, translation_y: f32, translation_z: f32,
  _pad0: u32, _pad1: u32,
  scene_to_source0: vec4f, scene_to_source1: vec4f, scene_to_source2: vec4f,
  _placement_pad: vec4u,
}
struct Channel {
  page_offset: u32, page_count: u32, window_start: f32, window_end: f32,
  opacity: f32, red: f32, green: f32, blue: f32,
}
struct Scene {
  frame_width: u32, frame_height: u32, layer_count: u32, ray_step: f32,
  annotation_count: u32, _pad0: u32, _pad1: u32, _pad2: u32,
  layers: array<Layer, 4>, channels: array<Channel, 16>,
}
@group(0) @binding(6) var<uniform> scene: Scene;
@group(0) @binding(7) var<storage, read_write> ray_distance: array<u32>;
// First-opacity ray distance as f32 bits; a ray with no opaque sample writes NO_HIT_BITS, the
// f32::INFINITY pattern the host reads as "no hit". The shader itself never forms a float
// infinity: Tint rejects a constant-evaluated one and WGSL lets implementations assume none at
// runtime. Inside the shader a miss is the finite NO_HIT distance; covering annotations always
// draw over a miss.
const NO_HIT_BITS: u32 = 0x7f800000u;
const NO_HIT: f32 = 3.0e38;
@group(0) @binding(8) var<storage, read> rays: array<u32>;
fn sample(location: u32) -> u32 {
  let page = location >> 20u; let offset = location & 0x000fffffu;
  if (page == 0u) { return page0[offset]; }
  if (page == 1u) { return page1[offset]; }
  if (page == 2u) { return page2[offset]; }
  return page3[offset];
}
fn srgb_to_linear(value: f32) -> f32 { if (value <= 0.04045) { return value / 12.92; } return pow((value + 0.055) / 1.055, 2.4); }
fn cross2(a: vec2f, b: vec2f, point: vec2f) -> f32 { return (point.x - a.x) * (b.y - a.y) - (point.y - a.y) * (b.x - a.x); }
struct AnnotationHit { covered: bool, ray_distance: f32, colour: vec3f }
fn annotation_hit(base: u32, pixel: vec2f) -> AnnotationHit {
  let kind = rays[base]; let packed_colour = rays[base + 2u];
  let encoded = vec3f(f32((packed_colour >> 16u) & 255u) / 255.0, f32((packed_colour >> 8u) & 255u) / 255.0, f32(packed_colour & 255u) / 255.0);
  let colour = vec3f(srgb_to_linear(encoded.r), srgb_to_linear(encoded.g), srgb_to_linear(encoded.b));
  let radius = bitcast<f32>(rays[base + 3u]); let a = vec2f(bitcast<f32>(rays[base + 4u]), bitcast<f32>(rays[base + 5u])); let ad = bitcast<f32>(rays[base + 6u]);
  if (kind == 1u) { return AnnotationHit(distance(pixel, a) <= radius, ad, colour); }
  let b = vec2f(bitcast<f32>(rays[base + 7u]), bitcast<f32>(rays[base + 8u])); let bd = bitcast<f32>(rays[base + 9u]);
  if (kind == 2u) { let ab = b - a; let d = dot(ab, ab); if (d == 0.0) { return AnnotationHit(distance(pixel, a) <= radius, ad, colour); } let t = clamp(dot(pixel-a, ab)/d, 0.0, 1.0); return AnnotationHit(distance(pixel, a+t*ab) <= radius, mix(ad,bd,t),colour); }
  if (kind == 3u) { let c = vec2f(bitcast<f32>(rays[base+10u]),bitcast<f32>(rays[base+11u])); let cd=bitcast<f32>(rays[base+12u]); let ab=cross2(a,b,pixel); let bc=cross2(b,c,pixel); let ca=cross2(c,a,pixel); let covered=(ab>=0.0&&bc>=0.0&&ca>=0.0)||(ab<=0.0&&bc<=0.0&&ca<=0.0); let denominator=cross2(a,b,c); if(abs(denominator)<=0.000001){return AnnotationHit(false,0.0,colour);} let bw=cross2(a,pixel,c)/denominator; let cw=cross2(a,b,pixel)/denominator; return AnnotationHit(covered,ad+bw*(bd-ad)+cw*(cd-ad),colour); }
  return AnnotationHit(false, 0.0, colour);
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) gid: vec3u) {
  if (gid.x >= scene.frame_width || gid.y >= scene.frame_height) { return; }
  let pixel = gid.x + scene.frame_width * gid.y;
  let ray_base = scene.annotation_count * 13u + pixel * 8u;
  let ray_origin = vec3f(bitcast<f32>(rays[ray_base]), bitcast<f32>(rays[ray_base + 1u]), bitcast<f32>(rays[ray_base + 2u]));
  let ray_direction = vec3f(bitcast<f32>(rays[ray_base + 3u]), bitcast<f32>(rays[ray_base + 4u]), bitcast<f32>(rays[ray_base + 5u]));
  let ray_start = bitcast<f32>(rays[ray_base + 6u]);
  let ray_end = bitcast<f32>(rays[ray_base + 7u]);
  var colour = vec3f(0.0); var opacity = 0.0;
  var first_distance = NO_HIT;
  if (ray_end > ray_start) {
    let steps = min(4096u, u32(ceil((ray_end - ray_start) / scene.ray_step)));
    for (var step = 0u; step < steps; step = step + 1u) {
      let travelled = ray_start + (f32(step) + 0.5) * scene.ray_step;
      if (travelled >= ray_end) { break; }
      let world = ray_origin + ray_direction * travelled;
      var sample_colour = vec3f(0.0); var sample_opacity = 0.0; var table_offset = 0u;
      for (var layer_index = 0u; layer_index < scene.layer_count; layer_index = layer_index + 1u) {
        let layer = scene.layers[layer_index];
        let source_world=vec3f(dot(layer.scene_to_source0,vec4f(world,1.0)),dot(layer.scene_to_source1,vec4f(world,1.0)),dot(layer.scene_to_source2,vec4f(world,1.0)));
        let voxel = (source_world - vec3f(layer.translation_x, layer.translation_y, layer.translation_z)) /
          vec3f(layer.scale_x, layer.scale_y, layer.scale_z) - vec3f(f32(layer.origin_x), f32(layer.origin_y), f32(layer.origin_z));
        var layer_colour = vec3f(0.0); var layer_opacity = 0.0;
        // Voxel-centred: nearest voxel, inside [-0.5, dimension - 0.5).
        if (all(voxel >= vec3f(-0.5)) && voxel.x < f32(layer.width) - 0.5 && voxel.y < f32(layer.height) - 0.5 && voxel.z < f32(layer.depth) - 0.5) {
          let coordinate = vec3u(floor(voxel + vec3f(0.5)));
          let voxel_index = coordinate.x + layer.width * (coordinate.y + layer.height * coordinate.z);
          for (var channel_index = 0u; channel_index < layer.channel_count; channel_index = channel_index + 1u) {
            let channel = scene.channels[layer.channel_offset + channel_index];
            let value = f32(sample(page_table[table_offset + channel_index * (layer.width * layer.height * layer.depth) + voxel_index]));
            var intensity = select(clamp((value - channel.window_start) / (channel.window_end - channel.window_start), 0.0, 1.0), select(0.0, 1.0, value >= channel.window_end), channel.window_start == channel.window_end);
            if ((channel.page_count & 0x80000000u) != 0u) { intensity = 1.0 - intensity; }
            let alpha = intensity * channel.opacity;
            layer_colour = layer_colour + vec3f(channel.red, channel.green, channel.blue) * alpha;
            layer_opacity = min(1.0, layer_opacity + alpha);
          }
        }
        sample_colour = layer_colour + (1.0 - layer_opacity) * sample_colour;
        sample_opacity = layer_opacity + (1.0 - layer_opacity) * sample_opacity;
        table_offset = table_offset + layer.channel_count * (layer.width * layer.height * layer.depth);
      }
      let alpha = sample_opacity * 0.06;
      colour = colour + (1.0 - opacity) * sample_colour * 0.06;
      opacity = opacity + (1.0 - opacity) * alpha;
      if (opacity >= 0.01 && first_distance == NO_HIT) { first_distance = travelled; }
    }
  }
  for (var primitive = 0u; primitive < scene.annotation_count; primitive = primitive + 1u) {
    let hit = annotation_hit(primitive * 13u, vec2f(f32(gid.x), f32(gid.y)));
    if (hit.covered && (first_distance == NO_HIT || hit.ray_distance <= first_distance)) { let alpha = 1.0 - f32(rays[primitive * 13u + 2u] >> 24u) / 255.0; colour = hit.colour * alpha + colour * (1.0-alpha); opacity = alpha + opacity * (1.0-alpha); }
  }
  ray_distance[pixel] = select(bitcast<u32>(first_distance), NO_HIT_BITS, first_distance == NO_HIT);
  output[pixel * 2u] = pack2x16float(colour.rg);
  output[pixel * 2u + 1u] = pack2x16float(vec2f(colour.b, opacity));
}
"#;
