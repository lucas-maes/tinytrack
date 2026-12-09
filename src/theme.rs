use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::{env, fs, io};

fn default_font() -> String {
    "Ubuntu, -apple-system, BlinkMacSystemFont, sans-serif".to_string()
}

fn default_plot_font() -> String {
    "DejaVu Sans, sans-serif".to_string()
}

fn default_radius() -> u8 {
    6
}

fn default_palette() -> Vec<String> {
    PAL_DARK_VIVID.iter().map(|s| (*s).to_string()).collect()
}

fn default_theme_name() -> String {
    "midnight".to_string()
}

fn default_sync_secs() -> u64 {
    3
}

const PAL_DARK_VIVID: [&str; 12] = [
    "#60a5fa", "#fb923c", "#2dd4bf", "#c084fc", "#facc15", "#f472b6",
    "#4ade80", "#f87171", "#38bdf8", "#a3e635", "#e879f9", "#fbbf24",
];

const PAL_LIGHT_EDITORIAL: [&str; 12] = [
    "#2563eb", "#d95f36", "#0d9488", "#7c3aed", "#ca8a04", "#be185d",
    "#15803d", "#dc2626", "#0284c7", "#65a30d", "#9333ea", "#c2410c",
];

const PAL_CVD_DARK: [&str; 12] = [
    "#56b4e9", "#e69f00", "#009e73", "#f0e442", "#cc79a7", "#d55e00",
    "#88c0d0", "#ffb347", "#66c2a5", "#a6d854", "#e78ac3", "#fc8d62",
];

const PAL_CVD_LIGHT: [&str; 12] = [
    "#0072b2", "#d55e00", "#009e73", "#cc79a7", "#e69f00", "#56b4e9",
    "#332288", "#882255", "#117733", "#999933", "#44aa99", "#aa4499",
];

const PAL_ANSI_DARK: [&str; 12] = [
    "#5c9cff", "#ff875f", "#5fd7af", "#af87ff", "#ffd75f", "#ff5faf",
    "#87ff87", "#ff5f5f", "#5fd7ff", "#d7ff5f", "#d787ff", "#ffaf5f",
];

const PAL_ANSI_LIGHT: [&str; 12] = [
    "#005fd7", "#d75f00", "#00875f", "#8700af", "#af8700", "#af005f",
    "#008700", "#d70000", "#0087af", "#5f8700", "#5f00af", "#af5f00",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
    DashDot,
}

impl LineStyle {
    pub fn for_index(idx: usize, palette_len: usize) -> Self {
        match (idx / palette_len.max(1)) % 4 {
            0 => Self::Solid,
            1 => Self::Dashed,
            2 => Self::Dotted,
            _ => Self::DashDot,
        }
    }

    pub fn legend_glyph(self) -> &'static str {
        match self {
            Self::Solid => "━",
            Self::Dashed => "┅",
            Self::Dotted => "┈",
            Self::DashDot => "╍",
        }
    }

    pub fn svg_dasharray(self) -> Option<&'static str> {
        match self {
            Self::Solid => None,
            Self::Dashed => Some("7,4"),
            Self::Dotted => Some("2,3"),
            Self::DashDot => Some("7,3,2,3"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Theme {
    pub name: String,
    pub bg: String,
    pub fg: String,
    pub muted: String,
    pub border: String,
    pub accent: String,
    #[serde(default = "default_font")]
    pub font: String,
    #[serde(default = "default_plot_font")]
    pub plot_font: String,
    #[serde(default = "default_radius")]
    pub radius_px: u8,
    #[serde(default = "default_palette")]
    pub palette: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentSource {
    pub dir: String,
    #[serde(default)]
    pub ssh: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserConfig {
    #[serde(default = "default_theme_name")]
    pub theme: String,
    #[serde(default)]
    pub ema: f64,
    #[serde(default = "default_sync_secs")]
    pub sync_secs: u64,
    #[serde(default)]
    pub show_preempted: bool,
    #[serde(default)]
    pub recent_sources: Vec<RecentSource>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            theme: default_theme_name(),
            ema: 0.0,
            sync_secs: default_sync_secs(),
            show_preempted: false,
            recent_sources: Vec::new(),
        }
    }
}

pub fn record_recent_source(cfg: &mut UserConfig, dir: String, ssh: Option<String>) {
    let dir = dir.trim().to_string();
    let ssh = ssh.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if dir.is_empty() && ssh.is_none() {
        return;
    }
    let entry = RecentSource { dir, ssh };
    cfg.recent_sources.retain(|r| r != &entry);
    cfg.recent_sources.insert(0, entry);
    cfg.recent_sources.truncate(8);
}

fn mk_theme(
    name: &str,
    bg: &str,
    fg: &str,
    muted: &str,
    border: &str,
    accent: &str,
    pal: &[&str; 12],
) -> Theme {
    Theme {
        name: name.into(),
        bg: bg.into(),
        fg: fg.into(),
        muted: muted.into(),
        border: border.into(),
        accent: accent.into(),
        font: default_font(),
        plot_font: default_plot_font(),
        radius_px: 6,
        palette: pal.iter().map(|s| (*s).to_string()).collect(),
    }
}

pub fn builtin_themes() -> Vec<Theme> {
    vec![
        // Core & Grok CLI themes
        mk_theme("midnight", "#111318", "#e4e7ec", "#8b95a5", "#232730", "#60a5fa", &PAL_DARK_VIVID),
        mk_theme("grok-night", "#0d1117", "#e6edf3", "#8b949e", "#21262d", "#58a6ff", &PAL_DARK_VIVID),
        mk_theme("grok-day", "#ffffff", "#1f2328", "#656d76", "#d0d7de", "#0969da", &PAL_LIGHT_EDITORIAL),
        mk_theme("tokyo-night", "#1a1b26", "#c0caf5", "#7aa2f7", "#292e42", "#7aa2f7", &[
            "#7aa2f7", "#ff9e64", "#73daca", "#bb9af7", "#e0af68", "#f7768e",
            "#9ece6a", "#2ac3de", "#b4f9f8", "#c0caf5", "#db4b4b", "#1abc9c",
        ]),
        mk_theme("rose-pine-moon", "#232136", "#e0def4", "#908caa", "#393552", "#c4a7e7", &[
            "#9ccfd8", "#ea9a97", "#3e8fb0", "#c4a7e7", "#f6c177", "#eb6f92",
            "#a3be8c", "#f28fad", "#89dceb", "#cba6f7", "#fab387", "#94e2d5",
        ]),
        mk_theme("oscura-midnight", "#0b0d12", "#e2e6ef", "#7b8496", "#1d222d", "#818cf8", &PAL_DARK_VIVID),
        // Claude Code themes (including Okabe-Ito CVD-safe & ANSI)
        mk_theme("claude-dark", "#1c1917", "#f5f5f4", "#a8a29e", "#2e2926", "#d97757", &[
            "#d97757", "#60a5fa", "#34d399", "#c084fc", "#fbbf24", "#f472b6",
            "#38bdf8", "#a3e635", "#fb923c", "#2dd4bf", "#f87171", "#e879f9",
        ]),
        mk_theme("claude-light", "#faf8f5", "#1c1917", "#78716c", "#e7e2da", "#c96442", &[
            "#c96442", "#2563eb", "#0d9488", "#7c3aed", "#ca8a04", "#be185d",
            "#15803d", "#dc2626", "#0284c7", "#65a30d", "#9333ea", "#ea580c",
        ]),
        mk_theme("dark-daltonized", "#12141a", "#edf2f7", "#9aa5b1", "#2a2f3a", "#56b4e9", &PAL_CVD_DARK),
        mk_theme("light-daltonized", "#fafafa", "#1a202c", "#64748b", "#e2e8f0", "#0072b2", &PAL_CVD_LIGHT),
        mk_theme("dark-ansi", "#0f1115", "#e5e7eb", "#9ca3af", "#262a33", "#5c9cff", &PAL_ANSI_DARK),
        mk_theme("light-ansi", "#fcfcfc", "#111827", "#6b7280", "#d1d5db", "#005fd7", &PAL_ANSI_LIGHT),
        // Codex & classic developer themes
        mk_theme("catppuccin-mocha", "#1e1e2e", "#cdd6f4", "#a6adc8", "#313244", "#89b4fa", &[
            "#89b4fa", "#fab387", "#94e2d5", "#cba6f7", "#f9e2af", "#f38ba8",
            "#a6e3a1", "#89dceb", "#f5c2e7", "#74c7ec", "#eba0ac", "#b4befe",
        ]),
        mk_theme("catppuccin-latte", "#eff1f5", "#4c4f69", "#6c6f85", "#ccd0da", "#1e66f5", &[
            "#1e66f5", "#fe640b", "#179299", "#8839ef", "#df8e1d", "#d20f39",
            "#40a02b", "#04a5e5", "#ea76cb", "#209fb5", "#e64553", "#7287fd",
        ]),
        mk_theme("dracula", "#282a36", "#f8f8f2", "#6272a4", "#44475a", "#bd93f9", &[
            "#8be9fd", "#ffb86c", "#50fa7b", "#bd93f9", "#f1fa8c", "#ff79c6",
            "#ff5555", "#69ff94", "#a4ffff", "#d6acff", "#ffffa5", "#ff92df",
        ]),
        mk_theme("monokai", "#272822", "#f8f8f2", "#75715e", "#3e3d32", "#a6e22e", &[
            "#66d9ef", "#fd971f", "#a6e22e", "#ae81ff", "#e6db74", "#f92672",
            "#38bdf8", "#fb7185", "#4ade80", "#c084fc", "#facc15", "#2dd4bf",
        ]),
        mk_theme("solarized-dark", "#002b36", "#93a1a1", "#657b83", "#073642", "#268bd2", &[
            "#268bd2", "#cb4b16", "#2aa198", "#6c71c4", "#b58900", "#d33682",
            "#859900", "#dc322f", "#58a6ff", "#f59e0b", "#2dd4bf", "#a78bfa",
        ]),
        mk_theme("solarized-light", "#fdf6e3", "#586e75", "#93a1a1", "#eee8d5", "#268bd2", &[
            "#268bd2", "#cb4b16", "#2aa198", "#6c71c4", "#b58900", "#d33682",
            "#859900", "#dc322f", "#0284c7", "#c2410c", "#0f766e", "#7c3aed",
        ]),
        mk_theme("nord", "#2e3440", "#eceff4", "#9aa5b8", "#3b4252", "#88c0d0", &[
            "#88c0d0", "#d08770", "#a3be8c", "#b48ead", "#ebcb8b", "#bf616a",
            "#81a1c1", "#8fbcbb", "#5e81ac", "#e5c07b", "#98c379", "#c678dd",
        ]),
        mk_theme("gruvbox", "#282828", "#ebdbb2", "#a89984", "#3c3836", "#fabd2f", &[
            "#83a598", "#fe8019", "#b8bb26", "#d3869b", "#fabd2f", "#fb4934",
            "#8ec07c", "#458588", "#d65d0e", "#98971a", "#b16286", "#cc241d",
        ]),
        mk_theme("paper", "#fcfefb", "#3e4952", "#64707a", "#e4e4e7", "#2563eb", &PAL_LIGHT_EDITORIAL),
        Theme {
            name: "terminal".into(),
            bg: "#0d0f12".into(),
            fg: "#d6dde6".into(),
            muted: "#78828e".into(),
            border: "#22272e".into(),
            accent: "#94a3b8".into(),
            font: "ui-monospace, SFMono-Regular, Menlo, monospace".into(),
            plot_font: default_plot_font(),
            radius_px: 4,
            palette: PAL_DARK_VIVID.iter().map(|s| (*s).to_string()).collect(),
        },
    ]
}

fn config_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("tinytrack");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config").join("tinytrack");
        }
    }
    PathBuf::from(".tinytrack")
}

pub fn themes_dir() -> PathBuf {
    config_dir().join("themes")
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

fn load_themes_from_dir(dir: &Path, out: &mut Vec<Theme>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    paths.sort();

    for path in paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut theme) = serde_json::from_str::<Theme>(&raw) else {
            continue;
        };
        if theme.name.trim().is_empty() {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                theme.name = stem.to_string();
            } else {
                continue;
            }
        }
        if theme.palette.is_empty() {
            theme.palette = default_palette();
        }
        if let Some(slot) = out.iter_mut().find(|t| t.name.eq_ignore_ascii_case(&theme.name)) {
            *slot = theme;
        } else {
            out.push(theme);
        }
    }
}

pub fn load_all_themes() -> Vec<Theme> {
    let mut themes = builtin_themes();
    load_themes_from_dir(Path::new("./themes"), &mut themes);
    load_themes_from_dir(&themes_dir(), &mut themes);
    themes
}

pub fn get_theme(name: &str) -> Theme {
    let themes = load_all_themes();
    themes
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
        .cloned()
        .unwrap_or_else(|| builtin_themes().into_iter().next().unwrap())
}

pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    match s.len() {
        6 => {
            let r = u8::from_str_radix(&s[0..2], 16).ok()?;
            let g = u8::from_str_radix(&s[2..4], 16).ok()?;
            let b = u8::from_str_radix(&s[4..6], 16).ok()?;
            Some((r, g, b))
        }
        3 => {
            let r = u8::from_str_radix(&s[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&s[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&s[2..3], 16).ok()? * 17;
            Some((r, g, b))
        }
        _ => None,
    }
}

pub fn load_config() -> UserConfig {
    let path = config_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(cfg: &UserConfig) -> io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(path, format!("{json}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_themes_present() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 22);
        assert_eq!(themes[0].name, "midnight");
        assert_eq!(UserConfig::default().theme, "midnight");
        assert_eq!(get_theme("nonexistent-theme").name, "midnight");
        for t in &themes {
            assert!(
                t.palette.len() >= 12,
                "theme {} has only {} palette colors",
                t.name,
                t.palette.len()
            );
            assert!(parse_hex_rgb(&t.bg).is_some(), "bad bg in {}", t.name);
            assert!(parse_hex_rgb(&t.fg).is_some(), "bad fg in {}", t.name);
        }
        assert_eq!(LineStyle::for_index(0, 12), LineStyle::Solid);
        assert_eq!(LineStyle::for_index(12, 12), LineStyle::Dashed);
        assert_eq!(LineStyle::for_index(24, 12), LineStyle::Dotted);
        assert_eq!(LineStyle::for_index(36, 12), LineStyle::DashDot);
        assert_eq!(LineStyle::Dashed.svg_dasharray(), Some("7,4"));
    }

    #[test]
    fn hex_rgb_parsing() {
        assert_eq!(parse_hex_rgb("#fcfefb"), Some((0xfc, 0xfe, 0xfb)));
        assert_eq!(parse_hex_rgb("2563eb"), Some((37, 99, 235)));
        assert_eq!(parse_hex_rgb("#0f8"), Some((0, 255, 136)));
        assert_eq!(parse_hex_rgb("#zzzzzz"), None);
        assert_eq!(parse_hex_rgb("#12"), None);
    }

    #[test]
    fn custom_theme_override() {
        let dir = env::temp_dir().join(format!("tinytrack-theme-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("paper.json"),
            r##"{"name":"paper","bg":"#ffffff","fg":"#111111","muted":"#666666","border":"#dddddd","accent":"#0000ff"}"##,
        )
        .unwrap();
        fs::write(dir.join("broken.json"), r#"{not valid json"#).unwrap();

        let mut list = builtin_themes();
        load_themes_from_dir(&dir, &mut list);
        let paper = list.iter().find(|t| t.name == "paper").unwrap();
        assert_eq!(paper.bg, "#ffffff");
        assert_eq!(paper.fg, "#111111");
        assert_eq!(list.len(), 22);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_sources_dedup_and_cap() {
        let mut cfg = UserConfig::default();
        for i in 0..10 {
            record_recent_source(&mut cfg, format!("/runs/{i}"), None);
        }
        assert_eq!(cfg.recent_sources.len(), 8);
        assert_eq!(cfg.recent_sources[0].dir, "/runs/9");
        record_recent_source(&mut cfg, "/runs/5".into(), None);
        assert_eq!(cfg.recent_sources.len(), 8);
        assert_eq!(cfg.recent_sources[0].dir, "/runs/5");
    }
}
