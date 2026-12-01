//! The shared stage bind group (`@group(1)` in `stages.wgsl`): tone curve
//! tables, the Finishing LUT texture and the Finishing params. Every pipeline
//! that includes the pointwise stages uses [`pipeline_layout`], so one stage
//! layout serves render and compute passes alike and pass-specific resources
//! stay in `@group(0)`.
use filter_core::curve;

/// The bind group index of the shared stage resources.
pub(crate) const GROUP: u32 = 1;

/// The layout of the shared stage group, for render (fragment) and compute passes.
pub(crate) fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let visibility = wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE;
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("shared stage bindings"),
        entries: &[
            uniform(0, visibility, Some(curve::UNIFORM_BYTES as u64)),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                count: None,
            },
            uniform(2, visibility, Some(crate::lut::PARAM_BYTES)),
        ],
    })
}

/// Bind one consumer's curve tables, LUT texture and Finishing params.
pub(crate) fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    curves: &wgpu::Buffer,
    lut: &wgpu::TextureView,
    finish: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: curves.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(lut),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: finish.as_entire_binding(),
            },
        ],
    })
}

/// A pipeline layout of a pass-specific `@group(0)` and the shared stage group.
pub(crate) fn pipeline_layout(
    device: &wgpu::Device,
    label: &str,
    pass: &wgpu::BindGroupLayout,
    stages: &wgpu::BindGroupLayout,
) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(pass), Some(stages)],
        immediate_size: 0,
    })
}

/// A uniform buffer entry.
pub(crate) fn uniform(
    binding: u32,
    visibility: wgpu::ShaderStages,
    min_size: Option<u64>,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: min_size.and_then(wgpu::BufferSize::new),
        },
        count: None,
    }
}

/// A read-write storage buffer entry for compute passes.
pub(crate) fn storage(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// A 2D float texture read with `textureLoad` in compute passes.
pub(crate) fn source_texture(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}
