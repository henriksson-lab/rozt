//! Shared renderer values below the WGPU execution modules.

pub(crate) const PAGE_COUNT: u32 = 4;
pub(crate) const PAGE_BYTES: u64 = 4 * 1024 * 1024;
const OFFSET_BITS: u32 = 20;
pub(crate) const PAGE_WORDS: usize = PAGE_BYTES as usize / std::mem::size_of::<u32>();

pub const MAX_PORTABLE_SCENE_RAY_STEPS: u32 = 4_096;
pub const MAX_PORTABLE_SCENE_CHANNELS: usize = PAGE_COUNT as usize * PAGE_COUNT as usize;

#[derive(Debug, PartialEq)]
pub struct PortableSceneGpuPacket {
    pub config: [u32; 264],
    pub page_table: Vec<u32>,
    pub rays: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TransferFunction {
    pub(crate) color_linear: [f32; 3],
    pub(crate) color_srgb: [u8; 3],
    pub(crate) window: [f32; 2],
    pub(crate) opacity: f32,
    pub(crate) inverted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RayAxis {
    Z,
    Y,
    X,
}

impl RayAxis {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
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

    pub(super) fn shader_value(self) -> u32 {
        match self {
            Self::Z => 0,
            Self::Y => 1,
            Self::X => 2,
        }
    }
}

pub(super) struct ProjectionChannel {
    pub(super) voxels: Vec<u16>,
    pub(super) transfer: TransferFunction,
}

pub(crate) fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn bytes_of_u32(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

pub(super) fn pack_page_location(offset: usize) -> u32 {
    let page = offset / PAGE_WORDS;
    let page_offset = offset % PAGE_WORDS;
    debug_assert!(page < PAGE_COUNT as usize);
    ((page as u32) << OFFSET_BITS) | page_offset as u32
}

pub(super) fn storage_buffer(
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

pub(super) fn storage_layout(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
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

pub(super) fn uniform_layout(binding: u32) -> wgpu::BindGroupLayoutEntry {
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

pub(super) fn buffer_entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}
