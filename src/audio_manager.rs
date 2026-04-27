use log::error;

use crate::config_manager::ConfigManager;

#[derive(Clone, Debug)]
pub struct AudioState {
    pub volume: f32,
    pub is_muted: bool,
    pub virtual_is_default: bool,
    pub virtual_is_loaded: bool,
    /// Raw node.name of the current system default sink; empty when virtual is default.
    pub current_default_sink: String,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            volume: 1.0,
            is_muted: false,
            virtual_is_default: false,
            virtual_is_loaded: false,
            current_default_sink: String::new(),
        }
    }
}

#[derive(Debug)]
pub enum PollCmd {
    PollNow,
    #[allow(dead_code)]
    Shutdown,
}

/// Reads current volume for `sink` (node name or `@DEFAULT_SINK@`). Returns 0.0–1.5.
pub fn read_volume(sink: &str) -> Option<f32> {
    let out = std::process::Command::new("pactl")
        .args(["get-sink-volume", sink])
        .output()
        .map_err(|e| error!("pactl get-sink-volume: {e}"))
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // "Volume: front-left: 49152 /  75% / -8.14 dB,   front-right: ..."
    let pct_str = text
        .split('/')
        .nth(1)?
        .trim()
        .trim_end_matches('%')
        .trim()
        .to_string();
    pct_str
        .parse::<f32>()
        .map_err(|e| error!("volume parse '{}': {e}", pct_str))
        .ok()
        .map(|v| (v / 100.0).clamp(0.0, 1.5))
}

/// Reads mute state for `sink`.
pub fn read_mute(sink: &str) -> Option<bool> {
    let out = std::process::Command::new("pactl")
        .args(["get-sink-mute", sink])
        .output()
        .map_err(|e| error!("pactl get-sink-mute: {e}"))
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if text.contains("yes") {
        Some(true)
    } else if text.contains("no") {
        Some(false)
    } else {
        None
    }
}

/// Returns `(virtual_is_default, raw_sink_name)`.
/// `raw_sink_name` is always the node.name reported by pactl (empty on error).
/// When virtual is default, `raw_sink_name` equals `VIRTUAL_SINK_NAME`.
pub fn read_default_sink() -> (bool, String) {
    let out = match std::process::Command::new("pactl")
        .arg("get-default-sink")
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            error!("pactl get-default-sink: {e}");
            return (false, String::new());
        }
    };
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let is_virtual = name == ConfigManager::VIRTUAL_SINK_NAME;
    (is_virtual, name)
}

/// Returns true iff the virtual surround sink is currently loaded in PipeWire.
/// Uses `pactl list sinks short` (tab-separated: id, node.name, driver, format, state).
pub fn is_virtual_loaded() -> bool {
    let out = match std::process::Command::new("pactl")
        .args(["list", "sinks", "short"])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            error!("pactl list sinks short: {e}");
            return false;
        }
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().any(|line| {
        line.split('\t').nth(1).map(|s| s.trim()) == Some(ConfigManager::VIRTUAL_SINK_NAME)
    })
}

/// Fire-and-forget: set volume for `sink`.
pub fn apply_volume(sink: &str, volume: f32) {
    let pct = format!("{:.0}%", (volume * 100.0).round());
    if let Err(e) = std::process::Command::new("pactl")
        .args(["set-sink-volume", sink, &pct])
        .spawn()
    {
        error!("pactl set-sink-volume: {e}");
    }
}

/// Fire-and-forget: set mute state for `sink`.
pub fn apply_mute(sink: &str, muted: bool) {
    let val = if muted { "1" } else { "0" };
    if let Err(e) = std::process::Command::new("pactl")
        .args(["set-sink-mute", sink, val])
        .spawn()
    {
        error!("pactl set-sink-mute: {e}");
    }
}

/// Fire-and-forget: set system default sink.
pub fn set_default_sink(name: &str) {
    if let Err(e) = std::process::Command::new("pactl")
        .args(["set-default-sink", name])
        .spawn()
    {
        error!("pactl set-default-sink: {e}");
    }
}
