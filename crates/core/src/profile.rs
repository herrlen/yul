//! Profilordner. Yul hieß früher Lenny: ein altes Profil wird beim ersten Start übernommen.

use std::fs;
use std::path::{Path, PathBuf};

/// `old`/`new` sind die Datenordner (`…\Lenny\data`, `…\Yul\data`). Gibt den Ordner zurück,
/// den Yul benutzen soll.
///
/// - Kein altes Profil oder neues schon da: `new`.
/// - Sonst den ganzen App-Ordner umbenennen (`…\Lenny` → `…\Yul`), bzw. nur den Datenordner,
///   wenn es `…\Yul` schon gibt; danach `lenny.db*` → `yul.db*`.
/// - Klappt das Umbenennen nicht (alte Instanz läuft noch), bleibt es diesmal bei `old` –
///   die Datenbank wird dann nicht angefasst, Yul öffnet `lenny.db` über [`db_file`].
pub fn migrate(old: &Path, new: &Path) -> PathBuf {
    if new.exists() || !old.is_dir() {
        return new.to_path_buf();
    }
    let moved = match (old.parent(), new.parent()) {
        (Some(op), Some(np)) if !np.exists() => fs::rename(op, np),
        _ => new.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::rename(old, new)),
    };
    match moved {
        Ok(()) => {
            log::info!("Profil von {} nach {} übernommen", old.display(), new.display());
            for ext in ["", "-wal", "-shm"] {
                let from = new.join(format!("lenny.db{ext}"));
                if from.exists()
                    && let Err(e) = fs::rename(&from, new.join(format!("yul.db{ext}")))
                {
                    log::warn!("{} umbenennen: {e}", from.display());
                }
            }
            new.to_path_buf()
        }
        Err(e) => {
            log::warn!("Altes Lenny-Profil {} übernehmen: {e} – nutze es diesmal direkt", old.display());
            old.to_path_buf()
        }
    }
}

/// Datenbankdatei im Profil: `yul.db`, in einem noch nicht übernommenen Lenny-Profil `lenny.db`.
pub fn db_file(dir: &Path) -> PathBuf {
    let yul = dir.join("yul.db");
    let lenny = dir.join("lenny.db");
    if !yul.exists() && lenny.exists() { lenny } else { yul }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yul-profile-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn moves_whole_app_folder_and_renames_db() {
        let r = root("move");
        let (old, new) = (r.join("Lenny/data"), r.join("Yul/data"));
        fs::create_dir_all(old.join("snapshots")).unwrap();
        fs::write(old.join("lenny.db"), b"db").unwrap();
        fs::write(old.join("lenny.db-wal"), b"wal").unwrap();
        fs::write(old.join("snapshots/1.webp"), b"img").unwrap();

        assert_eq!(migrate(&old, &new), new);
        assert!(!r.join("Lenny").exists());
        assert_eq!(fs::read(new.join("yul.db")).unwrap(), b"db");
        assert_eq!(fs::read(new.join("yul.db-wal")).unwrap(), b"wal");
        assert!(new.join("snapshots/1.webp").exists());
        assert_eq!(db_file(&new), new.join("yul.db"));
        // Zweiter Start: nichts mehr zu tun.
        assert_eq!(migrate(&old, &new), new);
        let _ = fs::remove_dir_all(&r);
    }

    #[test]
    fn keeps_existing_yul_profile() {
        let r = root("keep");
        let (old, new) = (r.join("Lenny/data"), r.join("Yul/data"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("lenny.db"), b"alt").unwrap();
        assert_eq!(migrate(&old, &new), new);
        assert!(old.join("lenny.db").exists(), "altes Profil bleibt unangetastet");
        let _ = fs::remove_dir_all(&r);
    }

    #[test]
    fn moves_only_data_when_app_folder_exists() {
        let r = root("data");
        let (old, new) = (r.join("Lenny/data"), r.join("Yul/data"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(r.join("Yul")).unwrap();
        fs::write(old.join("lenny.db"), b"db").unwrap();
        assert_eq!(migrate(&old, &new), new);
        assert!(new.join("yul.db").exists());
        let _ = fs::remove_dir_all(&r);
    }

    #[test]
    fn no_old_profile() {
        let r = root("none");
        let new = r.join("Yul/data");
        assert_eq!(migrate(&r.join("Lenny/data"), &new), new);
        assert_eq!(db_file(&new), new.join("yul.db"));
        let _ = fs::remove_dir_all(&r);
    }
}
