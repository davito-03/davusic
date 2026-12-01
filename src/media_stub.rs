// Controles multimedia del sistema desactivados (Android, macOS…). La API es la
// misma que en Linux (MPRIS), Windows (SMTC) e iOS para que el resto del backend
// no necesite `cfg`. En Android los gestiona la interfaz con el puente nativo.
use tauri::AppHandle;

use crate::audio::AudioHandle;

#[derive(Clone)]
pub struct MediaControls;

impl MediaControls {
    pub fn spawn(_app: AppHandle, _audio: AudioHandle) -> Self {
        Self
    }

    pub fn update_track(
        &self,
        _id: &str,
        _title: &str,
        _artist: &str,
        _album: &str,
        _duration: f64,
        _art_url: Option<String>,
    ) {
    }

    pub fn set_playing(&self, _playing: bool) {}

    pub fn sync(&self, _playing: bool, _seconds: f64) {}

    pub fn seeked(&self, _seconds: f64) {}

    pub fn set_modes(&self, _repeat: &str, _shuffle: bool) {}

    pub fn set_volume(&self, _value: f64) {}

    pub fn clear(&self) {}
}
