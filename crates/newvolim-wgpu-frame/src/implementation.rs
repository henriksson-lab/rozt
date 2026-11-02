//! Native capability-scoped WGPU rendering implementation.

use newvolim_render::{
    NativeLayerDescriptor, NativePortableCameraDrawInput, NativePortableDrawInput,
    NativePortableFrameInput, NativePortableSceneCameraDrawInput, NativePortableVolumeInput,
    PortableChannelTransfer, PortablePageSubmission, PortablePageUpload, PortableScalarType,
};
use newvolim_scene::{LayerId, LayerTransform};
use std::{sync::mpsc, time::Instant};

/// Maximum uncompressed uint16 volume accepted by the bounded orthogonal renderer.
pub const MAX_ORTHOGONAL_VOLUME_BYTES: u64 = PAGE_BYTES * PAGE_COUNT as u64;

/// An in-memory uint16 volume projection request.
///
/// Dataset access and output encoding deliberately remain outside this API.
pub struct OrthogonalVolumeInput<'a> {
    pub voxels: &'a [u16],
    pub dimensions_xyz: [usize; 3],
    pub transfer: PortableChannelTransfer,
    pub axis: RayAxis,
    pub ray_step: f32,
    pub annotation_words: &'a [u32],
    pub warm_iterations: u32,
}

/// Render an orthogonal uint16 projection without exposing page-layout or GPU-path decisions.
pub fn render_u16_orthogonal(
    input: OrthogonalVolumeInput<'_>,
) -> Result<RenderedProjection, String> {
    let OrthogonalVolumeInput {
        voxels,
        dimensions_xyz,
        transfer,
        axis,
        ray_step,
        annotation_words,
        warm_iterations,
    } = input;
    let transfer = TransferFunction {
        color_linear: transfer
            .color_srgb
            .map(|component| srgb_to_linear(f32::from(component) / 255.0)),
        color_srgb: transfer.color_srgb,
        window: [transfer.window_start as f32, transfer.window_end as f32],
        opacity: transfer.opacity,
        inverted: transfer.inverted,
    };
    if !transfer.window.iter().all(|value| value.is_finite()) {
        return Err("orthogonal volume window cannot be represented as f32".into());
    }
    if voxels.len() <= common::PAGE_WORDS {
        let volume = direct_volume_input(voxels, dimensions_xyz, transfer)?;
        let [width, height] = axis.output_dimensions(dimensions_xyz);
        let draw = NativePortableDrawInput::new(
            volume,
            [
                u32::try_from(width).map_err(|_| "orthogonal width exceeds u32")?,
                u32::try_from(height).map_err(|_| "orthogonal height exceeds u32")?,
            ],
            newvolim_render::PortableCameraControls::new([0, 0], 1.0)
                .map_err(|error| error.to_string())?,
            annotation_words.to_vec(),
        )
        .map_err(|error| error.to_string())?;
        render_portable_draw(&draw, axis, ray_step, warm_iterations)
    } else {
        gpu::render_projection(
            voxels,
            dimensions_xyz,
            ProjectionRequest {
                axis,
                ray_step,
                transfer,
                annotation_words,
                camera_rays: None,
                frame_extent: None,
                warm_iterations,
            },
        )
    }
}

pub(crate) mod common;
use common::{
    buffer_entry, bytes_of_u32, srgb_to_linear, storage_buffer, storage_layout, uniform_layout,
    ProjectionChannel, TransferFunction, PAGE_BYTES, PAGE_COUNT,
};
pub use common::{
    PortableSceneGpuPacket, RayAxis, MAX_PORTABLE_SCENE_CHANNELS, MAX_PORTABLE_SCENE_RAY_STEPS,
};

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

pub(crate) fn direct_volume_input(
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
            inverted: transfer.inverted,
        },
    )
    .map_err(|error| error.to_string())
}

/// Length in physical coordinate-system units travelled by one axis-aligned voxel step. The
/// raw v3 reader is deliberately three-dimensional; composing the NGFF affine here means the
/// depth attachment stays valid for anisotropic data and for a rotated physical coordinate frame.
pub(crate) mod gpu;
use gpu::{render_projection_channels, ProjectionRequest};
pub use gpu::{RenderTiming, RenderedProjection};

pub(crate) mod encoding;
#[cfg(test)]
use encoding::half_to_f32;
pub use encoding::{encode_pfm, encode_pgm, encode_ppm};
use encoding::{linear_to_srgb_byte, unpack_f16_pair};

mod shader;
use shader::SCENE_SHADER;

#[cfg(test)]
mod tests;
