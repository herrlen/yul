//! Verweildauer im Stapel: Wie lange war ein Eintrag sichtbar, während jemand vor Yul saß?
//!
//! Ob jemand vor Yul sitzt, entscheidet die App. Gezählt wird in Stichproben: Jeder Frame
//! (mindestens alle [`TICK`]) addiert die Zeit seit dem letzten, höchstens [`MAX_GAP`] – fällt
//! ein Frame aus (Rechner schläft), zählt die Lücke nicht. Geschrieben wird gesammelt,
//! spätestens alle [`FLUSH`] und beim Wechsel.

use std::time::{Duration, Instant};

use crate::Store;

/// So oft wird gezählt, solange eine Seite sichtbar ist.
pub const TICK: Duration = Duration::from_secs(5);
const MAX_GAP: Duration = Duration::from_secs(10);
const FLUSH: Duration = Duration::from_secs(30);

pub struct Dwell {
    /// Eintrag und Zeitpunkt der letzten Stichprobe.
    last: Option<(i64, Instant)>,
    /// Noch nicht gespeicherte Zeit (Eintrag, ms).
    pending: Option<(i64, i64)>,
    flushed: Instant,
}

impl Default for Dwell {
    fn default() -> Self {
        Self::new()
    }
}

impl Dwell {
    pub fn new() -> Self {
        Self { last: None, pending: None, flushed: Instant::now() }
    }

    /// `watching`: Eintrag, der gerade angesehen wird (sichtbar, Nutzer anwesend), sonst `None`.
    pub fn tick(&mut self, store: &Store, watching: Option<i64>) {
        let now = Instant::now();
        if let (Some((id, at)), Some(w)) = (self.last, watching)
            && id == w
        {
            let ms = now.duration_since(at).min(MAX_GAP).as_millis() as i64;
            match &mut self.pending {
                Some((p, total)) if *p == id => *total += ms,
                _ => {
                    self.flush(store);
                    self.pending = Some((id, ms));
                }
            }
        }
        self.last = watching.map(|id| (id, now));
        if watching.is_none() || self.flushed.elapsed() >= FLUSH {
            self.flush(store);
        }
    }

    /// Gesammelte Zeit speichern (auch beim Beenden aufrufen).
    pub fn flush(&mut self, store: &Store) {
        self.flushed = Instant::now();
        let Some((id, ms)) = self.pending.take() else { return };
        if ms > 0
            && let Err(e) = store.add_snapshot_time(id, ms)
        {
            log::warn!("Verweildauer speichern: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_while_watching_same_entry() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_snapshot("https://a.test/", 'B').unwrap();
        let b = store.create_snapshot("https://b.test/", 'B').unwrap();
        let mut d = Dwell::new();
        let ago = |ms| Instant::now() - Duration::from_millis(ms);
        // Erste Stichprobe zählt nichts, die zweite die Zeit dazwischen.
        d.last = Some((a, ago(3000)));
        d.tick(&store, Some(a));
        // Lange Lücke (Ruhezustand) zählt höchstens MAX_GAP.
        d.last = Some((a, ago(600_000)));
        d.tick(&store, Some(a));
        // Wechsel zu b: a wird gespeichert, b beginnt bei null.
        d.tick(&store, Some(b));
        d.tick(&store, None);
        let ms = store.snapshot(a).unwrap().unwrap().active_ms;
        assert!((12_900..13_200).contains(&ms), "{ms}");
        assert!(store.snapshot(b).unwrap().unwrap().active_ms < 100);
    }
}
