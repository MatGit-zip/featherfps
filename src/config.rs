//! Settings, stored as a plain `featherfps.ini` next to the executable.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [(Corner, &str); 4] = [
        (Corner::TopLeft, "top-left"),
        (Corner::TopRight, "top-right"),
        (Corner::BottomLeft, "bottom-left"),
        (Corner::BottomRight, "bottom-right"),
    ];

    fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub corner: Corner,
    pub margin: i32,
    pub font_size: i32,
    pub opacity: u8,
    pub refresh_ms: u32,
    pub compact: bool,
    pub gpu: bool,
    pub cpu: bool,
    pub ram: bool,
    pub lows: bool,
    pub graph: bool,
    pub exclude: Vec<String>,
}

const EXCLUDE: &str = "explorer.exe, dwm.exe, searchhost.exe, startmenuexperiencehost.exe, \
    shellexperiencehost.exe, windowsterminal.exe, chrome.exe, msedge.exe, firefox.exe, \
    discord.exe, steamwebhelper.exe, code.exe, claude.exe, notepad.exe, taskmgr.exe, \
    systemsettings.exe";

impl Default for Config {
    fn default() -> Self {
        Self {
            corner: Corner::TopLeft,
            margin: 12,
            font_size: 15,
            opacity: 140,
            refresh_ms: 250,
            compact: false,
            gpu: true,
            cpu: true,
            ram: true,
            lows: true,
            graph: true,
            exclude: split_list(EXCLUDE),
        }
    }
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_lowercase())
        .filter(|x| !x.is_empty())
        .collect()
}

impl Config {
    pub fn path() -> PathBuf {
        std::env::current_exe()
            .unwrap_or_default()
            .with_file_name("featherfps.ini")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    /// Best effort: a read-only folder only means settings are not remembered.
    pub fn save(&self) {
        let _ = std::fs::write(Self::path(), self.to_text());
    }

    /// Unknown keys and bad values are ignored and keep their defaults.
    fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for line in text.trim_start_matches('\u{feff}').lines() {
            if line.trim_start().starts_with(['#', ';']) {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let flag = |old: bool| match value {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                _ => old,
            };
            let int =
                |old: i32, lo: i32, hi: i32| value.parse().map_or(old, |v: i32| v.clamp(lo, hi));
            match key.trim() {
                "corner" => {
                    if let Some(x) = Corner::ALL.iter().find(|x| x.1 == value) {
                        c.corner = x.0;
                    }
                }
                "margin" => c.margin = int(c.margin, 0, 500),
                "font_size" => c.font_size = int(c.font_size, 8, 72),
                "opacity" => c.opacity = int(c.opacity as i32, 0, 255) as u8,
                "refresh_ms" => c.refresh_ms = int(c.refresh_ms as i32, 100, 1000) as u32,
                "compact" => c.compact = flag(c.compact),
                "gpu" => c.gpu = flag(c.gpu),
                "cpu" => c.cpu = flag(c.cpu),
                "ram" => c.ram = flag(c.ram),
                "lows" => c.lows = flag(c.lows),
                "graph" => c.graph = flag(c.graph),
                "exclude" => c.exclude = split_list(value),
                _ => {}
            }
        }
        c
    }

    fn to_text(&self) -> String {
        format!(
            "# FeatherFPS settings. After editing, choose \"Reload settings\" in the tray menu.\n\
             \n\
             # top-left, top-right, bottom-left or bottom-right\n\
             corner = {}\n\
             # Distance from the edges of the game window, in pixels\n\
             margin = {}\n\
             font_size = {}\n\
             # Background darkness, 0 (none) to 255 (solid)\n\
             opacity = {}\n\
             # How often the overlay updates, 100 to 1000\n\
             refresh_ms = {}\n\
             # 1 = show only the FPS line\n\
             compact = {}\n\
             \n\
             gpu = {}\n\
             cpu = {}\n\
             ram = {}\n\
             # Average and 1% low over the last 10 seconds\n\
             lows = {}\n\
             # Frame time graph\n\
             graph = {}\n\
             \n\
             # Programs that never get an overlay\n\
             exclude = {}\n",
            self.corner.name(),
            self.margin,
            self.font_size,
            self.opacity,
            self.refresh_ms,
            self.compact as u8,
            self.gpu as u8,
            self.cpu as u8,
            self.ram as u8,
            self.lows as u8,
            self.graph as u8,
            self.exclude.join(", "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = Config {
            corner: Corner::BottomRight,
            compact: true,
            exclude: vec!["a b.exe".into(), "c.exe".into()],
            ..Config::default()
        };
        assert_eq!(Config::parse(&c.to_text()), c);
    }

    #[test]
    fn bad_values_keep_defaults_and_ranges_are_clamped() {
        let c =
            Config::parse("corner = middle\nfont_size = x\nopacity = 999\nrefresh_ms=1\njunk\n");
        assert_eq!(c.corner, Corner::TopLeft);
        assert_eq!(c.font_size, Config::default().font_size);
        assert_eq!((c.opacity, c.refresh_ms), (255, 100));
    }
}
