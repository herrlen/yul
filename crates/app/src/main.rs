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
mod servo_mac;
#[cfg(target_os = "macos")]
mod snapshot_mac;
#[cfg(windows)]
mod snapshot_win;
mod stack;
mod theme;
mod tile;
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

    let result = eframe::run_native(
        "Yul",
        options,
        Box::new(move |cc| Ok(Box::new(app::Yul::new(cc, t0)))),
    );
    // Startet OpenGL auf diesem Rechner nicht, einmal mit DX12 neu starten. Das Fenster
    // entsteht vor dem Profil – bis hierher wurde nichts angelegt. Ein zweites
    // run_native im selben Prozess geht nicht (winit erlaubt nur eine Event-Loop).
    #[cfg(windows)]
    if let Err(e) = &result
        && std::env::var_os("WGPU_BACKEND").is_none()
    {
        log::warn!("OpenGL-Start fehlgeschlagen ({e}) – starte mit DX12 neu");
        let restarted = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(std::env::args_os().skip(1))
                .env("WGPU_BACKEND", "dx12")
                .spawn()
        });
        match restarted {
            Ok(_) => return Ok(()),
            Err(err) => log::error!("Neustart mit DX12 fehlgeschlagen: {err}"),
        }
    }
    result
}

/// Schneller Start: unter Windows OpenGL. DX12 legt in wgpu beim Start auf jeder
/// Grafikkarte testweise ein Gerät an und lädt dabei alle Treiber – auf einem Laptop
/// mit Intel- und NVIDIA-GPU 2,4 s und ~210 MB, mit OpenGL 0,2 s und ~105 MB
/// (gemessen am 6. Dezember 2026; Vulkan: 3,1 s und ~370 MB). Für eine Leiste reicht
/// OpenGL. Mit `WGPU_BACKEND=dx12` usw. lässt sich das weiterhin übersteuern.
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
    use eframe::wgpu;

    let mut cfg = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(setup) = &mut cfg.wgpu_setup {
        setup.power_preference = wgpu::PowerPreference::LowPower;
        if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
            setup.instance_descriptor.backends = wgpu::Backends::GL;
        }
    }
    cfg
}
