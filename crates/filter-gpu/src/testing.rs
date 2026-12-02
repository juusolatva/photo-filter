//! Software-adapter devices for GPU tests in this and dependent crates.
//!
//! Tests must fail rather than skip when no software adapter exists, so these
//! panic instead of returning `Option`.

/// The software (fallback) adapter on the primary backends, honoring
/// `WGPU_BACKEND` like the app does. Panics if there is none.
pub fn software_adapter() -> wgpu::Adapter {
    software_instance_and_adapter().1
}

/// [`software_adapter`] with the instance that owns it, for callers that
/// build an `egui_wgpu::RenderState`. Both are created once per test process
/// and shared; every device requested from them is still independent.
pub fn software_instance_and_adapter() -> (wgpu::Instance, wgpu::Adapter) {
    static SHARED: std::sync::OnceLock<(wgpu::Instance, wgpu::Adapter)> =
        std::sync::OnceLock::new();
    SHARED.get_or_init(create_instance_and_adapter).clone()
}

fn create_instance_and_adapter() -> (wgpu::Instance, wgpu::Adapter) {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY)
                & wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                force_fallback_adapter: true,
                ..Default::default()
            })
            .await
            .expect("software adapter required");
        eprintln!("Software GPU: {:?}", adapter.get_info());
        (instance, adapter)
    })
}

/// The device the app requests ([`crate::device_descriptor`]), on the
/// software adapter.
pub fn software_device() -> (wgpu::Device, wgpu::Queue) {
    app_device(&software_adapter())
}

/// The device the app requests ([`crate::device_descriptor`]) on `adapter`.
pub fn app_device(adapter: &wgpu::Adapter) -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(adapter.request_device(&crate::device_descriptor(adapter)))
        .expect("software device with the app's limits")
}

/// A software device with explicit limits, for tests of limit handling such
/// as a texture cap that forces tiling or a missing resource.
pub fn software_device_with_limits(limits: wgpu::Limits) -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(software_adapter().request_device(&wgpu::DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    }))
    .expect("software device with the requested limits")
}
