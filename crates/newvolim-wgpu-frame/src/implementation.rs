//! A native capability-scoped WGPU frame proof.
//!
//! It intentionally supports only the bounded raw Zarr v3 subset implemented by `newvolim-io`.
//! The command assembles an authorized local, HTTPS, or S3 OME-Zarr volume, resolves every sample
//! through the same packed static-page table selected by Stage-0, and writes opacity plus an
//! optional OME-coloured projection.

use newvolim_render::{
    NativeLayerDescriptor, NativePortableCameraDrawInput, NativePortableDrawInput,
    NativePortableFrameInput, NativePortableSceneCameraDrawInput, NativePortableVolumeInput,
    PortableChannelTransfer, PortablePageSubmission, PortablePageUpload, PortableScalarType,
};
use newvolim_scene::{LayerId, LayerTransform};
use std::{sync::mpsc, time::Instant};

const PAGE_COUNT: u32 = 4;
const PAGE_BYTES: u64 = 4 * 1024 * 1024;
const OFFSET_BITS: u32 = 20;
const PAGE_WORDS: usize = PAGE_BYTES as usize / std::mem::size_of::<u32>();
/// The first scene pass has a fixed work bound per physical camera ray. Inputs that exceed it
/// must choose a coarser level or a smaller admitted region rather than silently truncating.
pub const MAX_PORTABLE_SCENE_RAY_STEPS: u32 = 4_096;
/// Four admitted layers can each retain four independently transferred channels. This is a
/// record-table limit, not an implicit promise that their payloads evade the shared four-page
/// residency bound.
pub const MAX_PORTABLE_SCENE_CHANNELS: usize = PAGE_COUNT as usize * PAGE_COUNT as usize;

/// Exact storage-buffer and uniform uploads consumed by the bounded scene compute pass. Keeping
/// this packet host-testable prevents its layer/channel ordinal mapping from becoming shader-only
/// behaviour.
#[derive(Debug, PartialEq)]
pub struct PortableSceneGpuPacket {
    pub config: [u32; 264],
    pub page_table: Vec<u32>,
    pub rays: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TransferFunction {
    color_linear: [f32; 3],
    color_srgb: [u8; 3],
    window: [f32; 2],
    opacity: f32,
    inverted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RayAxis {
    Z,
    Y,
    X,
}

impl RayAxis {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "z" | "Z" => Ok(Self::Z),
            "y" | "Y" => Ok(Self::Y),
            "x" | "X" => Ok(Self::X),
            _ => Err(format!("--axis must be x, y, or z; got {value:?}")),
        }
    }

    pub fn output_dimensions(self, [width, height, depth]: [usize; 3]) -> [usize; 2] {
        match self {
            Self::Z => [width, height],
            Self::Y => [width, depth],
            Self::X => [height, depth],
        }
    }

    fn shader_value(self) -> u32 {
        match self {
            Self::Z => 0,
            Self::Y => 1,
            Self::X => 2,
        }
    }
}

mod cli;
#[cfg(test)]
use cli::parse_arguments;
pub use cli::run;

mod source;

pub fn render_portable_draw(
    input: &NativePortableDrawInput,
    axis: RayAxis,
    ray_step: f32,
    warm_iterations: u32,
) -> Result<RenderedProjection, String> {
    // The axis recorder is the legacy/default route. A fitted Palace camera must be consumed via
    // the ray-table recorder rather than silently producing a frame from unrelated controls.
    if input.camera.orbit_delta != [0, 0] || input.camera.zoom != 1.0 {
        return Err(
            "portable draw has fitted camera controls; submit its per-pixel ray table to the ray recorder"
                .into(),
        );
    }
    let volume = &input.volume;
    if volume.scalar_type != PortableScalarType::Uint16 {
        return Err(
            "the native WGPU direct-volume path currently accepts uint16 pages only".into(),
        );
    }
    let channels = portable_volume_u16_channels(volume)?;
    let dimensions_xyz = volume.dimensions_xyz.map(|dimension| dimension as usize);
    let output_dimensions = axis.output_dimensions(dimensions_xyz);
    if input.extent_pixels
        != [
            u32::try_from(output_dimensions[0]).map_err(|_| "direct draw width exceeds u32")?,
            u32::try_from(output_dimensions[1]).map_err(|_| "direct draw height exceeds u32")?,
        ]
    {
        return Err("direct draw extent does not match its selected orthogonal projection".into());
    }
    render_projection_channels(
        &channels,
        dimensions_xyz,
        ProjectionRequest {
            axis,
            ray_step,
            transfer: channels[0].transfer,
            annotation_words: &input.annotation_words,
            camera_rays: None,
            frame_extent: None,
            warm_iterations,
        },
    )
}

/// Render a camera-complete portable packet using the exact per-pixel rays that projected its
/// annotations. Unlike the legacy axis route, this accepts arbitrary fitted Palace controls.
pub fn render_portable_camera_draw(
    input: &NativePortableCameraDrawInput,
    warm_iterations: u32,
) -> Result<RenderedProjection, String> {
    let volume = &input.draw.volume;
    if volume.scalar_type != PortableScalarType::Uint16 {
        return Err(
            "the native WGPU direct-volume path currently accepts uint16 pages only".into(),
        );
    }
    let channels = portable_volume_u16_channels(volume)?;
    let dimensions_xyz = volume.dimensions_xyz.map(|dimension| dimension as usize);
    let extent = input.draw.extent_pixels.map(|value| value as usize);
    render_projection_channels(
        &channels,
        dimensions_xyz,
        ProjectionRequest {
            axis: RayAxis::Z,
            ray_step: 1.0,
            transfer: channels[0].transfer,
            annotation_words: &input.draw.annotation_words,
            camera_rays: Some(&input.rays),
            frame_extent: Some(extent),
            warm_iterations,
        },
    )
}

/// Render an ordered, transformed portable scene from its one-authority physical world-ray
/// table. The fixed four-page residency bound and the 4,096-step per-ray limit were validated
/// before this function obtains an adapter.
pub fn render_portable_scene_camera_draw(
    input: &NativePortableSceneCameraDrawInput,
    warm_iterations: u32,
) -> Result<RenderedProjection, String> {
    let packet = prepare_portable_scene_gpu_packet(input)?;
    let [frame_width, frame_height] = input.draw.extent_pixels.map(|value| value as usize);
    let pixels = frame_width
        .checked_mul(frame_height)
        .ok_or_else(|| "portable scene frame dimensions overflow usize".to_owned())?;
    let started = Instant::now();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|error| format!("no WGPU adapter: {error}"))?;
    if adapter.limits().max_storage_buffers_per_shader_stage < PAGE_COUNT + 4 {
        return Err(
            "adapter does not expose enough storage buffers for portable scene rendering".into(),
        );
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("newvolim native WGPU scene"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .map_err(|error| format!("request_device failed: {error}"))?;
    let adapter_device_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let upload_started = Instant::now();
    let storage_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
    let pages: Vec<_> = (0..PAGE_COUNT)
        .map(|page| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("newvolim scene static page {page}")),
                size: PAGE_BYTES,
                usage: storage_usage,
                mapped_at_creation: false,
            })
        })
        .collect();
    for (page, words) in input
        .draw
        .scene
        .frame
        .page_submission
        .pages
        .iter()
        .enumerate()
    {
        queue.write_buffer(&pages[page], 0, &bytes_of_u32(words));
    }
    let page_table = storage_buffer(
        &device,
        "newvolim scene page table",
        &packet.page_table,
        false,
    );
    queue.write_buffer(&page_table, 0, &bytes_of_u32(&packet.page_table));
    let rays = storage_buffer(&device, "newvolim scene world rays", &packet.rays, false);
    queue.write_buffer(&rays, 0, &bytes_of_u32(&packet.rays));
    let config = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim scene config"),
        size: std::mem::size_of_val(&packet.config) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&config, 0, &bytes_of_u32(&packet.config));
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim scene RGBA16F"),
        size: (pixels * 8) as u64,
        usage: storage_usage | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let output_readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim scene RGBA16F readback"),
        size: (pixels * 8) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let distance = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim scene ray distance"),
        size: (pixels * 4) as u64,
        usage: storage_usage | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let distance_readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim scene ray distance readback"),
        size: (pixels * 4) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("newvolim scene layout"),
        entries: &[
            storage_layout(0, false),
            storage_layout(1, true),
            storage_layout(2, true),
            storage_layout(3, true),
            storage_layout(4, true),
            storage_layout(5, true),
            uniform_layout(6),
            storage_layout(7, false),
            storage_layout(8, true),
        ],
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("newvolim scene bind group"),
        layout: &layout,
        entries: &[
            buffer_entry(0, &output),
            buffer_entry(1, &page_table),
            buffer_entry(2, &pages[0]),
            buffer_entry(3, &pages[1]),
            buffer_entry(4, &pages[2]),
            buffer_entry(5, &pages[3]),
            buffer_entry(6, &config),
            buffer_entry(7, &distance),
            buffer_entry(8, &rays),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("newvolim scene pipeline layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("newvolim scene shader"),
        source: wgpu::ShaderSource::Wgsl(SCENE_SHADER.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("newvolim scene raymarch"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let setup_upload_ms = upload_started.elapsed().as_secs_f64() * 1_000.0;
    let dispatch_started = Instant::now();
    let dispatch = |encoder: &mut wgpu::CommandEncoder| {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(
            (frame_width as u32).div_ceil(8),
            (frame_height as u32).div_ceil(8),
            1,
        );
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    dispatch(&mut encoder);
    encoder.copy_buffer_to_buffer(&output, 0, &output_readback, 0, (pixels * 8) as u64);
    encoder.copy_buffer_to_buffer(&distance, 0, &distance_readback, 0, (pixels * 4) as u64);
    queue.submit([encoder.finish()]);
    let read = |buffer: &wgpu::Buffer| -> Result<Vec<u8>, String> {
        let (sender, receiver) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).unwrap()
            });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| error.to_string())?;
        receiver
            .recv()
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let bytes = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|error| error.to_string())?
            .to_vec();
        buffer.unmap();
        Ok(bytes)
    };
    let rgba_bytes = read(&output_readback)?;
    let distance_bytes = read(&distance_readback)?;
    let rgba = rgba_bytes
        .as_chunks::<4>()
        .0
        .as_chunks::<2>()
        .0
        .iter()
        .map(|words| {
            let rg = unpack_f16_pair(u32::from_ne_bytes(words[0]));
            let ba = unpack_f16_pair(u32::from_ne_bytes(words[1]));
            [
                linear_to_srgb_byte(rg[0]),
                linear_to_srgb_byte(rg[1]),
                linear_to_srgb_byte(ba[0]),
                (ba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        })
        .collect::<Vec<_>>();
    let ray_distances = distance_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| f32::from_ne_bytes(*word))
        .collect::<Vec<_>>();
    let warm_started = Instant::now();
    for _ in 0..warm_iterations {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        dispatch(&mut encoder);
        queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| error.to_string())?;
    }
    Ok(RenderedProjection {
        pixels: rgba.iter().map(|pixel| pixel[3]).collect(),
        rgba,
        ray_distances,
        timing: RenderTiming {
            adapter_device_ms,
            setup_upload_ms,
            dispatch_readback_ms: dispatch_started.elapsed().as_secs_f64() * 1_000.0,
            warm_iterations,
            warm_dispatch_ms: warm_started.elapsed().as_secs_f64() * 1_000.0,
        },
    })
}

struct ProjectionChannel {
    voxels: Vec<u16>,
    transfer: TransferFunction,
}

mod scene_packet;
pub use scene_packet::{
    pack_portable_scene_channels, pack_portable_scene_layers, portable_scene_ray_ranges,
    prepare_portable_scene_gpu_packet,
};

fn portable_volume_u16_channels(
    volume: &NativePortableVolumeInput,
) -> Result<Vec<ProjectionChannel>, String> {
    let descriptor = volume
        .frame
        .descriptors
        .first()
        .filter(|_| {
            volume.frame.descriptors.len() == 1 && volume.frame.descriptors[0].page_offset == 0
        })
        .ok_or_else(|| "direct portable volume has no single page-zero descriptor".to_owned())?;
    let _count = usize::try_from(descriptor.page_count)
        .ok()
        .filter(|count| (1..=PAGE_COUNT as usize).contains(count))
        .ok_or_else(|| "direct portable volume has an invalid page count".to_owned())?;
    volume
        .channels
        .iter()
        .map(|channel| {
            if channel.page_offset + channel.page_count > descriptor.page_count {
                return Err("direct portable channel range exceeds its descriptor pages".into());
            }
            let voxels = volume.frame.page_submission.pages
                [channel.page_offset as usize..(channel.page_offset + channel.page_count) as usize]
                .iter()
                .flatten()
                .copied()
                .map(|value| {
                    u16::try_from(value).map_err(|_| {
                        format!(
                            "uint16 direct-volume page contains out-of-range storage word {value}"
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let transfer = TransferFunction {
                color_linear: channel
                    .transfer
                    .color_srgb
                    .map(|component| srgb_to_linear(f32::from(component) / 255.0)),
                color_srgb: channel.transfer.color_srgb,
                window: [
                    channel.transfer.window_start as f32,
                    channel.transfer.window_end as f32,
                ],
                opacity: channel.transfer.opacity,
                inverted: channel.transfer.inverted,
            };
            if !transfer.window.iter().all(|value| value.is_finite()) {
                return Err("direct-volume native-unit window cannot be represented as f32".into());
            }
            Ok(ProjectionChannel { voxels, transfer })
        })
        .collect()
}

fn direct_volume_input(
    voxels: &[u16],
    dimensions_xyz: [usize; 3],
    transfer: TransferFunction,
) -> Result<NativePortableVolumeInput, String> {
    let dimensions_xyz = [
        u32::try_from(dimensions_xyz[0])
            .map_err(|_| "direct-volume X dimension does not fit portable u32")?,
        u32::try_from(dimensions_xyz[1])
            .map_err(|_| "direct-volume Y dimension does not fit portable u32")?,
        u32::try_from(dimensions_xyz[2])
            .map_err(|_| "direct-volume Z dimension does not fit portable u32")?,
    ];
    let submission = PortablePageSubmission::from_uploads([PortablePageUpload {
        page: 0,
        words: voxels.iter().map(|&voxel| u32::from(voxel)).collect(),
    }])
    .map_err(|error| error.to_string())?;
    let frame = NativePortableFrameInput::new(
        vec![NativeLayerDescriptor {
            layer_id: LayerId(0),
            page_offset: 0,
            page_count: 1,
            transform: LayerTransform::IDENTITY,
        }],
        submission,
    )
    .map_err(|error| error.to_string())?;
    NativePortableVolumeInput::new(
        frame,
        dimensions_xyz,
        PortableScalarType::Uint16,
        PortableChannelTransfer {
            color_srgb: transfer.color_srgb,
            window_start: f64::from(transfer.window[0]),
            window_end: f64::from(transfer.window[1]),
            opacity: transfer.opacity,
            inverted: false,
        },
    )
    .map_err(|error| error.to_string())
}

fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Length in physical coordinate-system units travelled by one axis-aligned voxel step. The
/// raw v3 reader is deliberately three-dimensional; composing the NGFF affine here means the
/// depth attachment stays valid for anisotropic data and for a rotated physical coordinate frame.
mod gpu;
pub use gpu::RenderedProjection;
use gpu::{render_projection, render_projection_channels, ProjectionRequest, RenderTiming};

mod encoding;
#[cfg(test)]
use encoding::half_to_f32;
pub use encoding::{encode_pfm, encode_pgm, encode_ppm};
use encoding::{linear_to_srgb_byte, unpack_f16_pair};

fn bytes_of_u32(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

fn pack_page_location(offset: usize) -> u32 {
    let page = offset / PAGE_WORDS;
    let page_offset = offset % PAGE_WORDS;
    debug_assert!(page < PAGE_COUNT as usize);
    ((page as u32) << OFFSET_BITS) | page_offset as u32
}

fn storage_buffer(
    device: &wgpu::Device,
    label: &'static str,
    values: &[u32],
    copy_src: bool,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (values.len() * 4) as u64,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_DST
            | if copy_src {
                wgpu::BufferUsages::COPY_SRC
            } else {
                wgpu::BufferUsages::empty()
            },
        mapped_at_creation: false,
    })
}

fn storage_layout(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}
fn uniform_layout(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}
fn buffer_entry<'a>(binding: u32, buffer: &'a wgpu::Buffer) -> wgpu::BindGroupEntry<'a> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

mod shader;
use shader::SCENE_SHADER;

#[cfg(test)]
use source::{open_source, physical_ray_step, resolve_level, transfer_function, SourceArgument};

#[cfg(test)]
mod tests;
