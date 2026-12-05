//! Eigene Ressourcen für Servo: deutsche Fehlerseiten (Zertifikat, Netzwerk); alles andere
//! wie Servos eingebaute Standarddateien. Ersetzt `servo-default-resources`, deshalb ist das
//! Servo-Feature `bundled` aus (nur `bundled_freetype` bleibt).

use std::path::PathBuf;

use embedder_traits::resources::{Resource, ResourceBytes, ResourceReaderMethods};

/// Servos Standarddateien (im Servo-Checkout, relativ zu `ports/yul-host`).
macro_rules! servo_default {
    ($file:literal) => {
        &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../components/default-resources/resources/", $file))[..]
    };
}

struct YulResources;

impl ResourceReaderMethods for YulResources {
    fn sandbox_access_files(&self) -> Vec<PathBuf> {
        vec![]
    }
    fn sandbox_access_files_dirs(&self) -> Vec<PathBuf> {
        vec![]
    }
    fn read(&self, file: Resource) -> ResourceBytes {
        ResourceBytes::from_static(match file {
            Resource::BadCertHTML => &include_bytes!("../resources/badcert.html")[..],
            Resource::NetErrorHTML => &include_bytes!("../resources/neterror.html")[..],
            Resource::BluetoothBlocklist => servo_default!("gatt_blocklist.txt"),
            Resource::DomainList => servo_default!("public_domains.txt"),
            Resource::HstsPreloadList => servo_default!("hsts_preload.fstmap"),
            Resource::BrokenImageIcon => servo_default!("rippy.png"),
            Resource::CrashHTML => servo_default!("crash.html"),
            Resource::DirectoryListingHTML => servo_default!("directory-listing.html"),
            Resource::AboutMemoryHTML => servo_default!("about-memory.html"),
            Resource::DebuggerJS => servo_default!("debugger.js"),
            Resource::JsonViewerHTML => servo_default!("json-viewer.html"),
        })
    }
}

embedder_traits::submit_resource_reader!(&YulResources);
