// Im Release kein Konsolenfenster unter Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
#[cfg(target_os = "macos")]
mod compiler_mac;
#[cfg(windows)]
mod compiler_win;
#[cfg(windows)]
mod cookies_win;
mod engine;
#[cfg(windows)]
mod appcontainer;
#[cfg(windows)]
mod job;
mod keychain;
mod keys;
mod private;
mod servo_host;
#[cfg(target_os = "macos")]
mod snapshot_mac;
#[cfg(windows)]
mod snapshot_win;
mod stack;
mod updater;

use std::time::Instant;

fn main() -> eframe::Result {
    let t0 = Instant::now();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("yul=info"))
        .format_timestamp_millis()
        .init();
    // Bereitliegendes Update einspielen, bevor Fenster, Profil oder Servo benutzt werden.
    if updater::apply_pending() {
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Yul")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([480.0, 320.0]),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };

    eframe::run_native(
        "Yul",
        options,
        Box::new(move |cc| Ok(Box::new(app::Yul::new(cc, t0)))),
    )
}

/// Schneller Start: unter Windows nur DX12 (spart das Laden von Vulkan samt aller
/// installierten Overlay-Layer) und die stromsparende GPU – für eine Leiste reicht das.
/// Mit `WGPU_BACKEND=vulkan` usw. lässt sich das weiterhin übersteuern.
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
    use eframe::wgpu;

    let mut cfg = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(setup) = &mut cfg.wgpu_setup {
        setup.power_preference = wgpu::PowerPreference::LowPower;
        if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
            setup.instance_descriptor.backends = wgpu::Backends::DX12;
        }
    }
    cfg
}
