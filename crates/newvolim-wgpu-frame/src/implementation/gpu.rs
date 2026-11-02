use super::common::{
    buffer_entry, bytes_of_u32, pack_page_location, storage_buffer, storage_layout, uniform_layout,
    ProjectionChannel, RayAxis, TransferFunction, PAGE_BYTES, PAGE_COUNT, PAGE_WORDS,
};
use super::encoding::{linear_to_srgb_byte, unpack_f16_pair};
use super::shader::SHADER;
use newvolim_render::NativePortableDrawInput;
use std::{sync::mpsc, time::Instant};

pub(crate) struct ProjectionRequest<'a> {
    pub(crate) axis: RayAxis,
    pub(crate) ray_step: f32,
    pub(crate) transfer: TransferFunction,
    pub(crate) annotation_words: &'a [u32],
    pub(crate) camera_rays: Option<&'a [newvolim_render::PortableCameraRay]>,
    pub(crate) frame_extent: Option<[usize; 2]>,
    pub(crate) warm_iterations: u32,
}

pub(crate) fn render_projection(
    voxels: &[u16],
    dimensions_xyz: [usize; 3],
    request: ProjectionRequest<'_>,
) -> Result<RenderedProjection, String> {
    let channels = [ProjectionChannel {
        voxels: voxels.to_vec(),
        transfer: request.transfer,
    }];
    render_projection_channels(&channels, dimensions_xyz, request)
}

pub(super) fn render_projection_channels(
    channels: &[ProjectionChannel],
    dimensions_xyz: [usize; 3],
    request: ProjectionRequest<'_>,
) -> Result<RenderedProjection, String> {
    let ProjectionRequest {
        axis,
        ray_step,
        transfer: _,
        annotation_words,
        camera_rays,
        frame_extent,
        warm_iterations,
    } = request;
    let [width, height, depth] = dimensions_xyz;
    let voxel_count = width
        .checked_mul(height)
        .and_then(|count| count.checked_mul(depth))
        .ok_or_else(|| "volume dimensions overflow usize".to_owned())?;
    if channels.is_empty() || channels.len() > PAGE_COUNT as usize {
        return Err(format!(
            "portable direct renderer needs 1..={PAGE_COUNT} channels, got {}",
            channels.len()
        ));
    }
    if channels
        .iter()
        .any(|channel| channel.voxels.len() != voxel_count)
    {
        return Err(format!(
            "portable channel volume dimensions require {voxel_count} values each"
        ));
    }
    if !annotation_words.len().is_multiple_of(13) {
        return Err(format!(
            "annotation packet has {} words; projected primitives require exactly 13 words",
            annotation_words.len()
        ));
    }
    let annotation_count = annotation_words.len() / 13;
    if annotation_count > NativePortableDrawInput::MAX_ANNOTATION_PRIMITIVES {
        return Err(format!(
            "annotation packet has {annotation_count} primitives; portable capacity is {}",
            NativePortableDrawInput::MAX_ANNOTATION_PRIMITIVES
        ));
    }
    let pool_words = PAGE_WORDS * PAGE_COUNT as usize;
    if voxel_count
        .checked_mul(channels.len())
        .is_none_or(|words| words > pool_words)
    {
        return Err(format!(
            "{} channels × {voxel_count} voxels exceed the {PAGE_COUNT}-page portable pool of {pool_words} words",
            channels.len(),
        ));
    }
    let [frame_width, frame_height] =
        frame_extent.unwrap_or_else(|| axis.output_dimensions(dimensions_xyz));
    let frame_pixels = frame_width
        .checked_mul(frame_height)
        .ok_or_else(|| "frame dimensions overflow usize".to_owned())?;
    if let Some(rays) = camera_rays {
        if rays.len() != frame_pixels {
            return Err(format!(
                "camera ray table has {} entries; frame requires {frame_pixels}",
                rays.len()
            ));
        }
    }
    let adapter_device_started = Instant::now();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|error| format!("no WGPU adapter: {error}"))?;
    let limits = adapter.limits();
    if limits.max_storage_buffers_per_shader_stage < PAGE_COUNT + 4 {
        return Err(format!(
            "adapter exposes {} storage buffers/stage; the portable pool needs {}",
            limits.max_storage_buffers_per_shader_stage,
            PAGE_COUNT + 4
        ));
    }
    if limits.max_storage_buffer_binding_size < PAGE_BYTES {
        return Err(format!(
            "adapter storage binding limit {} is below {PAGE_BYTES}",
            limits.max_storage_buffer_binding_size
        ));
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("newvolim native WGPU frame"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .map_err(|error| format!("request_device failed: {error}"))?;
    let adapter_device_ms = adapter_device_started.elapsed().as_secs_f64() * 1_000.0;
    let setup_upload_started = Instant::now();
    let storage_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
    let pages: Vec<_> = (0..PAGE_COUNT)
        .map(|page| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("newvolim static brick page {page}")),
                size: PAGE_BYTES,
                usage: storage_usage,
                mapped_at_creation: false,
            })
        })
        .collect();
    let mut next_page = 0_usize;
    let mut page_table = Vec::with_capacity(voxel_count * channels.len());
    for channel in channels {
        if !channel
            .transfer
            .window
            .iter()
            .all(|value| value.is_finite())
            || channel.transfer.window[1] < channel.transfer.window[0]
            || !channel.transfer.opacity.is_finite()
            || !(0.0..=1.0).contains(&channel.transfer.opacity)
        {
            return Err("colour transfer has an invalid window or opacity".into());
        }
        let page_count = channel.voxels.len().div_ceil(PAGE_WORDS);
        if next_page
            .checked_add(page_count)
            .is_none_or(|end| end > PAGE_COUNT as usize)
        {
            return Err("direct portable channel pages exceed the fixed four-page pool".into());
        }
        let words: Vec<u32> = channel
            .voxels
            .iter()
            .map(|&voxel| u32::from(voxel))
            .collect();
        for page_offset in 0..page_count {
            let first = page_offset * PAGE_WORDS;
            let last = (first + PAGE_WORDS).min(words.len());
            queue.write_buffer(
                &pages[next_page + page_offset],
                0,
                &bytes_of_u32(&words[first..last]),
            );
        }
        page_table.extend(
            (0..voxel_count).map(|index| pack_page_location(next_page * PAGE_WORDS + index)),
        );
        next_page += page_count;
    }
    let page_table_buffer =
        storage_buffer(&device, "newvolim packed page table", &page_table, true);
    queue.write_buffer(&page_table_buffer, 0, &bytes_of_u32(&page_table));
    // WebGPU bindings may not have a zero-sized range. The explicit count in the uniform makes
    // this harmless placeholder inaccessible when there are no annotations.
    let mut packet_upload = annotation_words.to_vec();
    if let Some(rays) = camera_rays {
        packet_upload.extend(
            rays.iter()
                .flat_map(|ray| ray.origin_xyz.into_iter().chain(ray.direction_xyz))
                .map(f32::to_bits),
        );
    }
    if packet_upload.is_empty() {
        packet_upload.push(0);
    }
    let packet = storage_buffer(
        &device,
        "newvolim portable annotations and camera rays",
        &packet_upload,
        false,
    );
    queue.write_buffer(&packet, 0, &bytes_of_u32(&packet_upload));
    let mut config = [0_u32; 44];
    config[..10].copy_from_slice(&[
        width as u32,
        height as u32,
        depth as u32,
        frame_width as u32,
        frame_height as u32,
        axis.shader_value(),
        ray_step.to_bits(),
        u32::from(camera_rays.is_some()),
        annotation_count as u32,
        channels.len() as u32,
    ]);
    for (index, channel) in channels.iter().enumerate() {
        let base = 12 + index * 8;
        config[base..base + 8].copy_from_slice(&[
            channel.transfer.window[0].to_bits(),
            channel.transfer.window[1].to_bits(),
            channel.transfer.opacity.to_bits(),
            (index * voxel_count) as u32,
            channel.transfer.color_linear[0].to_bits(),
            channel.transfer.color_linear[1].to_bits(),
            channel.transfer.color_linear[2].to_bits(),
            u32::from(channel.transfer.inverted),
        ]);
    }
    let config_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim frame dimensions"),
        size: std::mem::size_of_val(&config) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&config_buffer, 0, &bytes_of_u32(&config));
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim linear RGBA16F projection"),
        // Two packed half-float pairs per pixel: RG then BA.
        size: (frame_pixels * 2 * std::mem::size_of::<u32>()) as u64,
        usage: storage_usage | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim linear RGBA16F projection readback"),
        size: (frame_pixels * 2 * std::mem::size_of::<u32>()) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let ray_distance = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim first-opacity ray distance"),
        size: (frame_pixels * std::mem::size_of::<f32>()) as u64,
        usage: storage_usage | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let ray_distance_readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("newvolim first-opacity ray distance readback"),
        size: (frame_pixels * std::mem::size_of::<f32>()) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("newvolim static-page layout"),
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
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("newvolim static-page bind group"),
        layout: &layout,
        entries: &[
            buffer_entry(0, &output),
            buffer_entry(1, &page_table_buffer),
            buffer_entry(2, &pages[0]),
            buffer_entry(3, &pages[1]),
            buffer_entry(4, &pages[2]),
            buffer_entry(5, &pages[3]),
            buffer_entry(6, &config_buffer),
            buffer_entry(7, &ray_distance),
            buffer_entry(8, &packet),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("newvolim static-page pipeline layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("newvolim raw-volume raymarch shader"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("newvolim raw-volume raymarch"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let setup_upload_ms = setup_upload_started.elapsed().as_secs_f64() * 1_000.0;
    let dispatch_readback_started = Instant::now();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(
            (frame_width as u32).div_ceil(8),
            (frame_height as u32).div_ceil(8),
            1,
        );
    }
    encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, (frame_pixels * 8) as u64);
    encoder.copy_buffer_to_buffer(
        &ray_distance,
        0,
        &ray_distance_readback,
        0,
        (frame_pixels * 4) as u64,
    );
    queue.submit([encoder.finish()]);
    let (sender, receiver) = mpsc::channel();
    readback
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
    let mapped = readback
        .slice(..)
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let rgba: Vec<[u8; 4]> = mapped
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
        .collect();
    drop(mapped);
    readback.unmap();
    let (sender, receiver) = mpsc::channel();
    ray_distance_readback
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
    let mapped = ray_distance_readback
        .slice(..)
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let ray_distances = mapped
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| f32::from_ne_bytes(*word))
        .collect();
    drop(mapped);
    ray_distance_readback.unmap();
    let warm_dispatch_started = Instant::now();
    for _ in 0..warm_iterations {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(
                (frame_width as u32).div_ceil(8),
                (frame_height as u32).div_ceil(8),
                1,
            );
        }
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
            dispatch_readback_ms: dispatch_readback_started.elapsed().as_secs_f64() * 1_000.0,
            warm_iterations,
            warm_dispatch_ms: warm_dispatch_started.elapsed().as_secs_f64() * 1_000.0,
        },
    })
}

pub struct RenderedProjection {
    pub pixels: Vec<u8>,
    pub rgba: Vec<[u8; 4]>,
    pub ray_distances: Vec<f32>,
    pub(crate) timing: RenderTiming,
}

/// Cold-path timing boundaries plus optional completed warm dispatches. The warm series reuses
/// the device, pipeline, bind group, and uploaded pages, but deliberately omits readback.
pub(crate) struct RenderTiming {
    pub(crate) adapter_device_ms: f64,
    pub(crate) setup_upload_ms: f64,
    pub(crate) dispatch_readback_ms: f64,
    pub(crate) warm_iterations: u32,
    pub(crate) warm_dispatch_ms: f64,
}

impl RenderTiming {
    /// Stable, dependency-free JSON for repeated local benchmark collection. Values are cold
    /// phase timings in milliseconds, while frame dimensions document the exact workload.
    pub(crate) fn as_json(&self, load_ms: f64, width: usize, height: usize) -> String {
        format!(
            concat!(
                "{{\"kind\":\"newvolim-native-wgpu-frame\",",
                "\"width\":{width},\"height\":{height},",
                "\"loadMs\":{load_ms:.6},",
                "\"adapterDeviceMs\":{adapter_device_ms:.6},",
                "\"setupUploadMs\":{setup_upload_ms:.6},",
                "\"dispatchReadbackMs\":{dispatch_readback_ms:.6},",
                "\"warmIterations\":{warm_iterations},",
                "\"warmDispatchMs\":{warm_dispatch_ms:.6}}}\n"
            ),
            width = width,
            height = height,
            load_ms = load_ms,
            adapter_device_ms = self.adapter_device_ms,
            setup_upload_ms = self.setup_upload_ms,
            dispatch_readback_ms = self.dispatch_readback_ms,
            warm_iterations = self.warm_iterations,
            warm_dispatch_ms = self.warm_dispatch_ms,
        )
    }
}
