//! Sparmodus fürs Vorladen: bei schwachem Akku, eingeschaltetem Energiesparmodus oder einer
//! getakteten Verbindung lädt Lenny nichts unsichtbar vor (Pool = 0).
//!
//! Geprüft wird in einem eigenen Thread alle [`INTERVAL`] – die Abfrage der Verbindungskosten
//! kann einige Millisekunden dauern und gehört nicht in den UI-Frame.
//! `LENNY_SAVER=battery|energy|metered` erzwingt einen Zustand (zum Testen).

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Unter diesem Akkustand (ohne Netzteil) wird nicht vorgeladen.
pub const LOW_BATTERY: u8 = 20;
const INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Saver {
    #[default]
    Off,
    /// Akkubetrieb mit diesem Ladestand (%).
    Battery(u8),
    Energy,
    Metered,
}

impl Saver {
    /// Grund fürs Abschalten, `None` = Vorladen erlaubt.
    pub fn reason(self) -> Option<String> {
        match self {
            Saver::Off => None,
            Saver::Battery(p) => Some(format!("Akku {p} %")),
            Saver::Energy => Some("Energiesparmodus".to_owned()),
            Saver::Metered => Some("getaktete Verbindung".to_owned()),
        }
    }
}

pub struct PowerWatch {
    state: Arc<Mutex<Saver>>,
    seen: Saver,
}

impl PowerWatch {
    pub fn start(repaint: egui::Context) -> Self {
        let first = check();
        let state = Arc::new(Mutex::new(first));
        let shared = Arc::clone(&state);
        let spawned = std::thread::Builder::new().name("lenny-power".into()).spawn(move || {
            loop {
                std::thread::sleep(INTERVAL);
                let now = check();
                let Ok(mut s) = shared.lock() else { return };
                if *s != now {
                    *s = now;
                    repaint.request_repaint();
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("Sparmodus-Überwachung: {e}");
        }
        if let Some(r) = first.reason() {
            log::info!("Sparmodus: {r} – kein Vorladen");
        }
        Self { state, seen: first }
    }

    pub fn current(&self) -> Saver {
        self.state.lock().map_or(Saver::Off, |s| *s)
    }

    /// Hat sich der Zustand seit dem letzten Aufruf geändert?
    pub fn changed(&mut self) -> bool {
        let now = self.current();
        if now == self.seen {
            return false;
        }
        self.seen = now;
        match now.reason() {
            Some(r) => log::info!("Sparmodus: {r} – kein Vorladen"),
            None => log::info!("Sparmodus aus – Vorladen wieder erlaubt"),
        }
        true
    }
}

fn check() -> Saver {
    match std::env::var("LENNY_SAVER").as_deref() {
        Ok("battery") => return Saver::Battery(LOW_BATTERY - 1),
        Ok("energy") => return Saver::Energy,
        Ok("metered") => return Saver::Metered,
        _ => {}
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        let mut s = SYSTEM_POWER_STATUS::default();
        // SAFETY: füllt nur die übergebene Struktur.
        if unsafe { GetSystemPowerStatus(&mut s) }.is_ok() {
            if s.SystemStatusFlag == 1 {
                return Saver::Energy;
            }
            // ACLineStatus 0 = Akkubetrieb; BatteryLifePercent 255 = unbekannt.
            if s.ACLineStatus == 0 && s.BatteryLifePercent < LOW_BATTERY {
                return Saver::Battery(s.BatteryLifePercent);
            }
        }
        if metered() {
            return Saver::Metered;
        }
    }
    Saver::Off
}

/// Getaktete Verbindung (Kosten fest/variabel, Roaming oder Datenlimit überschritten).
#[cfg(windows)]
fn metered() -> bool {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    let cost = || -> windows_core::Result<bool> {
        let c = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?;
        let t = c.NetworkCostType()?;
        Ok(t == NetworkCostType::Fixed || t == NetworkCostType::Variable || c.Roaming()? || c.OverDataLimit()?)
    };
    // Ohne Internetverbindung gibt es kein Profil – dann gilt nichts als getaktet.
    cost().unwrap_or(false)
}
