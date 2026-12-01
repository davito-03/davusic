// Continuación nativa de la cola.
//
// La cola de Davusic vive en la interfaz. En iOS el sistema suspende el proceso del
// WebView cuando la app pasa a segundo plano aunque el audio nativo siga sonando:
// la interfaz deja de encolar canciones y la música se paraba tras la siguiente ya
// encadenada. La interfaz comparte aquí la lista de las que deben sonar después y,
// si tras un cambio de pista no da señales de vida en unos segundos, el motor
// prepara y encadena la siguiente por su cuenta. Cuando la interfaz despierta se
// pone al día con los eventos `playback-advanced`.
use parking_lot::Mutex;

use crate::models::PlaybackRequest;

/// Como mucho se recuerdan estas canciones por delante de la actual.
const MAX_UPCOMING: usize = 60;

#[derive(Default)]
pub struct Continuation {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    upcoming: Vec<PlaybackRequest>,
    /// Sube cada vez que la interfaz envía la lista: así se sabe si está despierta.
    generation: u64,
}

impl Continuation {
    /// Lista nueva desde la interfaz (vacía para desactivar la continuación).
    pub fn set(&self, requests: Vec<PlaybackRequest>) {
        let mut inner = self.inner.lock();
        inner.upcoming = requests.into_iter().take(MAX_UPCOMING).collect();
        inner.generation = inner.generation.wrapping_add(1);
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().generation
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.inner.lock().upcoming.is_empty()
    }

    /// Empezó a sonar `started`: se olvida todo lo anterior (incluida ella) y se
    /// devuelve la siguiente junto con la generación de la lista. Si `started` no
    /// estaba en la lista, la interfaz cambió de rumbo y no se hace nada.
    pub fn advance_past(&self, started: &str) -> Option<(PlaybackRequest, u64)> {
        let mut inner = self.inner.lock();
        let position = inner.upcoming.iter().position(|req| req.id == started)?;
        inner.upcoming.drain(..=position);
        let next = inner.upcoming.first().cloned()?;
        Some((next, inner.generation))
    }

    /// La siguiente de la lista sin consumirla.
    pub fn peek(&self) -> Option<(PlaybackRequest, u64)> {
        let inner = self.inner.lock();
        inner
            .upcoming
            .first()
            .cloned()
            .map(|next| (next, inner.generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str) -> PlaybackRequest {
        PlaybackRequest {
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn advancing_drops_what_already_played_and_returns_the_next() {
        let queue = Continuation::default();
        assert!(queue.advance_past("a").is_none(), "sin lista no hace nada");
        queue.set(vec![req("b"), req("c"), req("d")]);
        let generation = queue.generation();
        let (next, seen) = queue.advance_past("b").expect("siguiente tras b");
        assert_eq!((next.id.as_str(), seen), ("c", generation));
        assert!(
            queue.advance_past("z").is_none(),
            "una pista ajena no toca la lista"
        );
        assert_eq!(queue.peek().map(|(r, _)| r.id), Some("c".into()));
        let (next, _) = queue.advance_past("c").expect("siguiente tras c");
        assert_eq!(next.id, "d");
        assert!(queue.advance_past("d").is_none(), "al final no queda nada");
        assert!(queue.is_empty());
    }

    #[test]
    fn repeat_one_keeps_offering_the_same_track() {
        let queue = Continuation::default();
        queue.set(vec![req("a"), req("a"), req("a")]);
        assert_eq!(queue.advance_past("a").map(|(r, _)| r.id), Some("a".into()));
        assert_eq!(queue.advance_past("a").map(|(r, _)| r.id), Some("a".into()));
        assert!(queue.advance_past("a").is_none());
    }

    #[test]
    fn a_new_list_marks_the_interface_as_awake() {
        let queue = Continuation::default();
        queue.set(vec![req("b")]);
        let before = queue.generation();
        queue.set(vec![req("b"), req("c")]);
        assert_ne!(queue.generation(), before);
        queue.set((0..200).map(|i| req(&i.to_string())).collect());
        assert_eq!(queue.inner.lock().upcoming.len(), MAX_UPCOMING);
    }
}
