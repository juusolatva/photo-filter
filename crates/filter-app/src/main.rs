mod app;
mod export;
mod history;
mod keys;
mod preview;
mod snapshot;
mod ui;
mod view;
use std::sync::Arc;

/// `std::thread::spawn` with a name, so panics and debuggers say which worker.
/// Like `spawn`, panics if the OS cannot create the thread. Linux truncates
/// names to 15 bytes, so keep them that short.
pub(crate) fn spawn_named<F>(name: &str, f: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .expect("failed to spawn thread")
}

/// Command-line options.
struct Args {
    software: bool,
    path: Option<std::path::PathBuf>,
}

/// Parse the command line. Returns None after printing `--help` or `--version`;
/// exits on a second image path.
fn parse_args() -> Option<Args> {
    let mut args = Args {
        software: false,
        path: None,
    };
    for arg in std::env::args_os().skip(1) {
        if arg == "--software-gpu" {
            args.software = true;
        } else if arg == "--help" || arg == "-h" {
            println!("Photo Filter Studio\nUsage: filter-app [--software-gpu] [--version] [IMAGE]");
            return None;
        } else if arg == "--version" || arg == "-V" {
            println!("filter-app {}", env!("CARGO_PKG_VERSION"));
            return None;
        } else if args.path.is_none() {
            args.path = Some(std::path::PathBuf::from(arg));
        } else {
            eprintln!("Expected at most one image path");
            std::process::exit(2);
        }
    }
    Some(args)
}

/// Device setup for Vulkan, DX12 or Metal, optionally on the software adapter.
/// Exits when the environment allows no supported backend.
fn wgpu_setup(software: bool) -> egui_wgpu::WgpuSetupCreateNew {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends =
        wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY) & wgpu::Backends::PRIMARY;
    if setup.instance_descriptor.backends.is_empty() {
        eprintln!("The image renderer needs Vulkan, DX12 or Metal; GL is unsupported.");
        std::process::exit(2);
    }
    setup.device_descriptor = Arc::new(filter_gpu::device_descriptor);
    if software {
        // eframe enumerates native adapters, so explicitly select the software device.
        setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
            adapters.iter().find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu && surface.is_none_or(|s| a.is_surface_supported(s)))
                .cloned().ok_or_else(|| "No software GPU found. Install Mesa lavapipe on Linux or enable WARP on Windows.".to_owned())
        }));
    }
    setup
}

fn main() -> eframe::Result {
    let Some(Args { software, path }) = parse_args() else {
        return Ok(());
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([640.0, 400.0]),
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: wgpu_setup(software).into(),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "Photo Filter Studio",
        options,
        Box::new(move |cc| Ok(Box::new(app::PhotoApp::new(cc, path)?))),
    )
}
