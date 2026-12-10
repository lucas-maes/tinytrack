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
    [
        "#60a5fa", "#fb923c", "#2dd4bf", "#c084fc", "#facc15", "#f472b6",
        "#4ade80", "#f87171", "#38bdf8", "#a3e635", "#e879f9", "#fbbf24",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect()
}

fn default_theme_name() -> String {
    "midnight".to_string()
}

fn default_sync_secs() -> u64 {
    3
}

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
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub surface_focus: Option<String>,
    #[serde(default)]
    pub row_highlight: Option<String>,
    #[serde(default)]
    pub filter_accent: Option<String>,
    #[serde(default = "default_font")]
    pub font: String,
    #[serde(default = "default_plot_font")]
    pub plot_font: String,
    #[serde(default = "default_radius")]
    pub radius_px: u8,
    #[serde(default = "default_palette")]
    pub palette: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalettePreset {
    pub name: &'static str,
    pub desc: &'static str,
    pub colors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentSource {
    #[serde(default)]
    pub kind: Option<String>,
    pub dir: String,
    #[serde(default)]
    pub ssh: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserConfig {
    #[serde(default = "default_theme_name")]
    pub theme: String,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub ema: f64,
    #[serde(default = "default_sync_secs")]
    pub sync_secs: u64,
    #[serde(default)]
    pub show_preempted: bool,
    #[serde(default)]
    pub vim_keys: bool,
    #[serde(default)]
    pub sync_media: Option<bool>,
    #[serde(default)]
    pub render: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f32>,
    #[serde(default)]
    pub recent_sources: Vec<RecentSource>,
    #[serde(default)]
    pub cmd_history: Vec<String>,
}

impl UserConfig {
    pub fn effective_line_width(&self) -> f32 {
        match self.line_width {
            Some(v) if v.is_finite() => v.clamp(0.4, 3.0),
            _ => 1.0,
        }
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            theme: default_theme_name(),
            palette: None,
            ema: 0.0,
            sync_secs: default_sync_secs(),
            show_preempted: false,
            vim_keys: false,
            sync_media: None,
            render: None,
            cache_dir: None,
            line_width: None,
            recent_sources: Vec::new(),
            cmd_history: Vec::new(),
        }
    }
}

pub fn record_recent_entry(
    cfg: &mut UserConfig,
    kind: Option<String>,
    dir: String,
    ssh: Option<String>,
) {
    let kind = kind.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let dir = dir.trim().to_string();
    let ssh = ssh.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if dir.is_empty() && ssh.is_none() {
        return;
    }
    let entry = RecentSource { kind, dir, ssh };
    cfg.recent_sources.retain(|r| r != &entry);
    cfg.recent_sources.insert(0, entry);
    cfg.recent_sources.truncate(8);
}

/// Append a submitted slash command to the shell-style history (oldest first,
/// duplicates moved to the end, capped at 200 entries).
pub fn record_cmd_history(cfg: &mut UserConfig, cmd: &str) {
    let cmd = cmd.trim();
    if cmd.is_empty() || cmd == "/" {
        return;
    }
    cfg.cmd_history.retain(|c| c != cmd);
    cfg.cmd_history.push(cmd.to_string());
    let excess = cfg.cmd_history.len().saturating_sub(200);
    cfg.cmd_history.drain(..excess);
}

pub fn record_recent_source(cfg: &mut UserConfig, dir: String, ssh: Option<String>) {
    record_recent_entry(cfg, None, dir, ssh);
}

fn mk_theme(
    name: &str,
    bg: &str,
    fg: &str,
    muted: &str,
    border: &str,
    accent: &str,
    pal: [&str; 12],
) -> Theme {
    Theme {
        name: name.into(),
        bg: bg.into(),
        fg: fg.into(),
        muted: muted.into(),
        border: border.into(),
        accent: accent.into(),
        surface: None,
        surface_focus: None,
        row_highlight: None,
        filter_accent: None,
        font: default_font(),
        plot_font: default_plot_font(),
        radius_px: 6,
        palette: pal.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn mk_pal(name: &'static str, desc: &'static str, colors: &[&str]) -> PalettePreset {
    PalettePreset {
        name,
        desc,
        colors: colors.iter().map(|s| (*s).to_string()).collect(),
    }
}

pub fn builtin_palettes() -> Vec<PalettePreset> {
    vec![
        mk_pal("theme", "Use active theme's own palette", &[]),
        mk_pal("okabe-ito", "Colorblind-safe Okabe-Ito", &[
            "#56b4e9", "#e69f00", "#009e73", "#f0e442", "#cc79a7", "#d55e00",
            "#0072b2", "#88c0d0", "#66c2a5", "#fc8d62", "#8da0cb", "#e78ac3",
        ]),
        mk_pal("viridis", "Perceptually uniform Viridis", &[
            "#fde725", "#b5de2b", "#6ece58", "#35b779", "#1f9e89", "#26828e",
            "#31688e", "#3e4989", "#482878", "#440154", "#90d743", "#21918c",
        ]),
        mk_pal("plasma", "High-contrast Plasma", &[
            "#f0f921", "#fca636", "#e16462", "#b12a90", "#6a00a8", "#0d0887",
            "#fdc527", "#f2844b", "#cc4778", "#9c179e", "#46039f", "#f89540",
        ]),
        mk_pal("tableau", "Classic Tableau 12", &[
            "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948",
            "#b07aa1", "#ff9da7", "#9c755f", "#bab0ac", "#1f77b4", "#17becf",
        ]),
        mk_pal("pastel", "Soft editorial pastel", &[
            "#93c5fd", "#fdba74", "#5eead4", "#d8b4fe", "#fde047", "#f9a8d4",
            "#86efac", "#fca5a5", "#7dd3fc", "#bef264", "#f0abfc", "#fcd34d",
        ]),
        mk_pal("neon", "Vivid synth / neon", &[
            "#00f5ff", "#ff2a85", "#39ff14", "#bf00ff", "#ffee00", "#ff6b00",
            "#00ffaa", "#ff0055", "#4d79ff", "#ccff00", "#ff44cc", "#00c8ff",
        ]),
        mk_pal("earth", "Warm muted earth tones", &[
            "#c27d38", "#6b8e6b", "#a65c47", "#4f7c8a", "#c9a648", "#8b6b8f",
            "#7a9a58", "#b86b52", "#5d8799", "#b5915a", "#9e6f7e", "#768948",
        ]),
        mk_pal("mono", "Crisp grayscale steps + dash styles", &[
            "#f8fafc", "#cbd5e1", "#94a3b8", "#64748b", "#e2e8f0", "#a1a1aa",
            "#71717a", "#d4d4d8", "#f1f5f9", "#b4bcc8", "#828c99", "#52525b",
        ]),
    ]
}

pub fn resolve_palette(theme: &Theme, override_name: Option<&str>) -> Vec<String> {
    let Some(name) = override_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return theme.palette.clone();
    };
    if name.eq_ignore_ascii_case("theme") {
        return theme.palette.clone();
    }
    if let Some(preset) = builtin_palettes()
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(name) && !p.colors.is_empty())
    {
        return preset.colors;
    }
    if let Some(other_theme) = load_all_themes()
        .into_iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))
    {
        return other_theme.palette;
    }
    theme.palette.clone()
}

pub fn builtin_themes() -> Vec<Theme> {
    vec![
        // Core & Grok CLI
        mk_theme("midnight", "#111318", "#e4e7ec", "#8b95a5", "#232730", "#60a5fa", [
            "#60a5fa", "#fb923c", "#2dd4bf", "#c084fc", "#facc15", "#f472b6",
            "#4ade80", "#f87171", "#38bdf8", "#a3e635", "#e879f9", "#fbbf24",
        ]),
        mk_theme("grok-night", "#0d1117", "#e6edf3", "#8b949e", "#21262d", "#58a6ff", [
            "#58a6ff", "#f78166", "#3fb950", "#d2a8ff", "#d29922", "#ff7b72",
            "#39c5cf", "#a5d6ff", "#ffa657", "#56d364", "#bc8cff", "#e3b341",
        ]),
        mk_theme("grok-day", "#ffffff", "#1f2328", "#656d76", "#d0d7de", "#0969da", [
            "#0969da", "#cf222e", "#1a7f37", "#8250df", "#9a6700", "#bf3989",
            "#0550ae", "#bc4c00", "#116329", "#6639ba", "#7d4e00", "#99286e",
        ]),
        mk_theme("tokyo-night", "#1a1b26", "#c0caf5", "#7aa2f7", "#292e42", "#7aa2f7", [
            "#7aa2f7", "#ff9e64", "#73daca", "#bb9af7", "#e0af68", "#f7768e",
            "#9ece6a", "#2ac3de", "#b4f9f8", "#9d7cd8", "#db4b4b", "#1abc9c",
        ]),
        mk_theme("tokyo-night-light", "#d5d6db", "#343b58", "#6c6e75", "#b4b5b9", "#34548a", [
            "#34548a", "#965027", "#166775", "#5a4a78", "#8f5e15", "#8c4351",
            "#485e30", "#0f4b6e", "#634f30", "#7847bd", "#b83b5e", "#1b7a78",
        ]),
        mk_theme("rose-pine-moon", "#232136", "#e0def4", "#908caa", "#393552", "#c4a7e7", [
            "#9ccfd8", "#ea9a97", "#3e8fb0", "#c4a7e7", "#f6c177", "#eb6f92",
            "#a3be8c", "#f28fad", "#89dceb", "#cba6f7", "#fab387", "#94e2d5",
        ]),
        mk_theme("rose-pine-dawn", "#faf4ed", "#575279", "#797593", "#dfdad9", "#907aa9", [
            "#286983", "#d7827e", "#56949f", "#907aa9", "#ea9d34", "#b4637a",
            "#4f7a65", "#c85a6e", "#3d8599", "#7d6499", "#c97a2e", "#3b7d72",
        ]),
        mk_theme("oscura-midnight", "#0b0d12", "#e2e6ef", "#7b8496", "#1d222d", "#818cf8", [
            "#818cf8", "#f59e0b", "#34d399", "#f472b6", "#38bdf8", "#fb7185",
            "#a78bfa", "#2dd4bf", "#facc15", "#60a5fa", "#fb923c", "#4ade80",
        ]),
        // Claude Code
        mk_theme("claude-dark", "#1c1917", "#f5f5f4", "#a8a29e", "#2e2926", "#d97757", [
            "#d97757", "#60a5fa", "#34d399", "#c084fc", "#fbbf24", "#f472b6",
            "#38bdf8", "#a3e635", "#fb923c", "#2dd4bf", "#f87171", "#e879f9",
        ]),
        mk_theme("claude-light", "#faf8f5", "#1c1917", "#78716c", "#e7e2da", "#c96442", [
            "#c96442", "#2563eb", "#0d9488", "#7c3aed", "#ca8a04", "#be185d",
            "#15803d", "#dc2626", "#0284c7", "#65a30d", "#9333ea", "#ea580c",
        ]),
        mk_theme("dark-daltonized", "#12141a", "#edf2f7", "#9aa5b1", "#2a2f3a", "#56b4e9", [
            "#56b4e9", "#e69f00", "#009e73", "#f0e442", "#cc79a7", "#d55e00",
            "#88c0d0", "#ffb347", "#66c2a5", "#a6d854", "#e78ac3", "#fc8d62",
        ]),
        mk_theme("light-daltonized", "#fafafa", "#1a202c", "#64748b", "#e2e8f0", "#0072b2", [
            "#0072b2", "#d55e00", "#009e73", "#cc79a7", "#e69f00", "#56b4e9",
            "#332288", "#882255", "#117733", "#999933", "#44aa99", "#aa4499",
        ]),
        mk_theme("dark-ansi", "#0f1115", "#e5e7eb", "#9ca3af", "#262a33", "#5c9cff", [
            "#5c9cff", "#ff875f", "#5fd7af", "#af87ff", "#ffd75f", "#ff5faf",
            "#87ff87", "#ff5f5f", "#5fd7ff", "#d7ff5f", "#d787ff", "#ffaf5f",
        ]),
        mk_theme("light-ansi", "#fcfcfc", "#111827", "#6b7280", "#d1d5db", "#005fd7", [
            "#005fd7", "#d75f00", "#00875f", "#8700af", "#af8700", "#af005f",
            "#008700", "#d70000", "#0087af", "#5f8700", "#5f00af", "#af5f00",
        ]),
        // Catppuccin family
        mk_theme("catppuccin-mocha", "#1e1e2e", "#cdd6f4", "#a6adc8", "#313244", "#89b4fa", [
            "#89b4fa", "#fab387", "#94e2d5", "#cba6f7", "#f9e2af", "#f38ba8",
            "#a6e3a1", "#89dceb", "#f5c2e7", "#74c7ec", "#eba0ac", "#b4befe",
        ]),
        mk_theme("catppuccin-macchiato", "#24273a", "#cad3f5", "#a5adcb", "#363a4f", "#8aadf4", [
            "#8aadf4", "#f5a97f", "#8bd5ca", "#c6a0f6", "#eed49f", "#ed8796",
            "#a6da95", "#91d7e3", "#f5bde6", "#7dc4e4", "#ee99a0", "#b7bdf8",
        ]),
        mk_theme("catppuccin-frappe", "#303446", "#c6d0f5", "#a5adce", "#414559", "#8caaee", [
            "#8caaee", "#ef9f76", "#81c8be", "#ca9ee6", "#e5c890", "#e78284",
            "#a6d189", "#99d1db", "#f4b8e4", "#85c1dc", "#ea999c", "#babbf1",
        ]),
        mk_theme("catppuccin-latte", "#eff1f5", "#4c4f69", "#6c6f85", "#ccd0da", "#1e66f5", [
            "#1e66f5", "#fe640b", "#179299", "#8839ef", "#df8e1d", "#d20f39",
            "#40a02b", "#04a5e5", "#ea76cb", "#209fb5", "#e64553", "#7287fd",
        ]),
        // Iconic editor & terminal themes
        mk_theme("kanagawa", "#1f1f28", "#dcd7ba", "#727169", "#2a2a37", "#7e9cd8", [
            "#7e9cd8", "#ffa066", "#7aa89f", "#957fb8", "#e6c384", "#e46876",
            "#98bb6c", "#7fb4ca", "#d27e99", "#c0a36e", "#ff5d62", "#6a9589",
        ]),
        mk_theme("everforest-dark", "#2d353b", "#d3c6aa", "#859289", "#3d484d", "#a7c080", [
            "#a7c080", "#e69875", "#83c092", "#d699b6", "#dbbc7f", "#e67e80",
            "#7fbbb3", "#b8cc92", "#e8a888", "#97cba4", "#dfb0c6", "#e2c896",
        ]),
        mk_theme("everforest-light", "#fdf6e3", "#5c6a72", "#939f91", "#e0dcc7", "#8da101", [
            "#8da101", "#f57d26", "#35a77c", "#df69ba", "#dfa000", "#f85552",
            "#3a94c5", "#6e8a1e", "#d6681e", "#2b8a66", "#ba5299", "#c28800",
        ]),
        mk_theme("one-dark", "#282c34", "#abb2bf", "#5c6370", "#3e4451", "#61afef", [
            "#61afef", "#d19a66", "#56b6c2", "#c678dd", "#e5c07b", "#e06c75",
            "#98c379", "#528bff", "#be5046", "#7ec699", "#d8a6ff", "#f0c674",
        ]),
        mk_theme("github-dark", "#0d1117", "#c9d1d9", "#8b949e", "#30363d", "#2f81f7", [
            "#2f81f7", "#f0883e", "#3fb950", "#a371f7", "#d29922", "#f85149",
            "#39c5cf", "#db61a2", "#79c0ff", "#56d364", "#ffa657", "#d2a8ff",
        ]),
        mk_theme("github-light", "#ffffff", "#24292f", "#57606a", "#d0d7de", "#0969da", [
            "#0969da", "#bc4c00", "#1a7f37", "#8250df", "#9a6700", "#cf222e",
            "#1b7c83", "#bf3989", "#218bff", "#2da44e", "#e16f24", "#a475f9",
        ]),
        mk_theme("ayu-dark", "#0b0e14", "#bfbdb6", "#636a72", "#1c212b", "#e6b450", [
            "#39bae6", "#ff8f40", "#aad94c", "#d2a6ff", "#e6b450", "#f07178",
            "#95e6cb", "#59c2ff", "#ffb454", "#7fd962", "#f26d78", "#ffee99",
        ]),
        mk_theme("ayu-mirage", "#1f2430", "#cccac2", "#707a8c", "#2d3444", "#ffcc66", [
            "#73d0ff", "#ffad66", "#d5ff80", "#dfbfff", "#ffcc66", "#f28779",
            "#95e6cb", "#5ccfe6", "#ffd173", "#bae67e", "#ff6666", "#f29e74",
        ]),
        mk_theme("dracula", "#282a36", "#f8f8f2", "#6272a4", "#44475a", "#bd93f9", [
            "#8be9fd", "#ffb86c", "#50fa7b", "#bd93f9", "#f1fa8c", "#ff79c6",
            "#ff5555", "#69ff94", "#a4ffff", "#d6acff", "#ffffa5", "#ff92df",
        ]),
        mk_theme("monokai", "#272822", "#f8f8f2", "#75715e", "#3e3d32", "#a6e22e", [
            "#66d9ef", "#fd971f", "#a6e22e", "#ae81ff", "#e6db74", "#f92672",
            "#38bdf8", "#fb7185", "#4ade80", "#c084fc", "#facc15", "#2dd4bf",
        ]),
        mk_theme("solarized-dark", "#002b36", "#93a1a1", "#657b83", "#073642", "#268bd2", [
            "#268bd2", "#cb4b16", "#2aa198", "#6c71c4", "#b58900", "#d33682",
            "#859900", "#dc322f", "#58a6ff", "#f59e0b", "#2dd4bf", "#a78bfa",
        ]),
        mk_theme("solarized-light", "#fdf6e3", "#586e75", "#93a1a1", "#eee8d5", "#268bd2", [
            "#268bd2", "#cb4b16", "#2aa198", "#6c71c4", "#b58900", "#d33682",
            "#859900", "#dc322f", "#0284c7", "#c2410c", "#0f766e", "#7c3aed",
        ]),
        mk_theme("nord", "#2e3440", "#eceff4", "#9aa5b8", "#3b4252", "#88c0d0", [
            "#88c0d0", "#d08770", "#a3be8c", "#b48ead", "#ebcb8b", "#bf616a",
            "#81a1c1", "#8fbcbb", "#5e81ac", "#e5c07b", "#98c379", "#c678dd",
        ]),
        mk_theme("gruvbox", "#282828", "#ebdbb2", "#a89984", "#3c3836", "#fabd2f", [
            "#83a598", "#fe8019", "#b8bb26", "#d3869b", "#fabd2f", "#fb4934",
            "#8ec07c", "#458588", "#d65d0e", "#98971a", "#b16286", "#cc241d",
        ]),
        mk_theme("synthwave", "#262335", "#ffffff", "#848bbd", "#34294f", "#ff7edb", [
            "#36f9f6", "#ff7edb", "#72f1b8", "#fede5d", "#fe4450", "#b893ce",
            "#03edf9", "#ff8b39", "#f97e72", "#a8ff60", "#e95678", "#c792ea",
        ]),
        mk_theme("vesper", "#101010", "#ffffff", "#a0a0a0", "#232323", "#ffc799", [
            "#ffc799", "#99ffe4", "#ff8080", "#a0a0ff", "#ffe599", "#ff99cc",
            "#80d4ff", "#b8ff99", "#ffb380", "#99d6c2", "#d499ff", "#e6e6e6",
        ]),
        mk_theme("paper", "#fcfefb", "#3e4952", "#64707a", "#e4e4e7", "#2563eb", [
            "#2563eb", "#d95f36", "#0d9488", "#7c3aed", "#ca8a04", "#be185d",
            "#15803d", "#dc2626", "#0284c7", "#65a30d", "#9333ea", "#c2410c",
        ]),
        Theme {
            name: "terminal".into(),
            bg: "#0d0f12".into(),
            fg: "#d6dde6".into(),
            muted: "#78828e".into(),
            border: "#22272e".into(),
            accent: "#94a3b8".into(),
            surface: None,
            surface_focus: None,
            row_highlight: None,
            filter_accent: None,
            font: "ui-monospace, SFMono-Regular, Menlo, monospace".into(),
            plot_font: default_plot_font(),
            radius_px: 4,
            palette: [
                "#e2e8f0", "#38bdf8", "#34d399", "#fbbf24", "#f87171", "#a78bfa",
                "#22d3ee", "#fb923c", "#4ade80", "#f472b6", "#94a3b8", "#facc15",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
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

pub fn keybindings_path() -> PathBuf {
    config_dir().join("keybindings.toml")
}

fn expand_tilde_with_home(raw: &str, home: Option<&str>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(h).join(rest);
        }
    } else if trimmed == "~" {
        if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(trimmed)
}

/// Resolve the unified tinytrack cache root directory with precedence:
/// 1. `TINYTRACK_CACHE_DIR` env var (non-empty)
/// 2. `UserConfig.cache_dir` (non-empty)
/// 3. `$XDG_CACHE_HOME/tinytrack` (non-empty)
/// 4. `$HOME/.cache/tinytrack` (fallback `/tmp/tinytrack-cache`)
pub fn resolve_cache_root_dir(
    env_override: Option<&str>,
    cfg_override: Option<&str>,
    xdg_cache: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    if let Some(v) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return expand_tilde_with_home(v, home);
    }
    if let Some(v) = cfg_override.map(str::trim).filter(|s| !s.is_empty()) {
        return expand_tilde_with_home(v, home);
    }
    if let Some(xdg) = xdg_cache.map(str::trim).filter(|s| !s.is_empty()) {
        return expand_tilde_with_home(xdg, home).join("tinytrack");
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".cache").join("tinytrack");
    }
    env::temp_dir().join("tinytrack-cache")
}

/// Unified cache root directory for imports, SSH sync, and ad-hoc table views.
pub fn cache_root_dir() -> PathBuf {
    let env_val = env::var("TINYTRACK_CACHE_DIR").ok();
    let cfg_val = load_config().cache_dir;
    let xdg_val = env::var("XDG_CACHE_HOME").ok();
    let home_val = env::var("HOME").ok();
    resolve_cache_root_dir(
        env_val.as_deref(),
        cfg_val.as_deref(),
        xdg_val.as_deref(),
        home_val.as_deref(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindings {
    pub ema: char,
    pub xaxis: char,
    pub yaxis: char,
    pub rename: char,
    pub export_tsv: char,
    pub export_png: char,
    pub copy_png: char,
    pub zoom_out: char,
    pub zoom_in: char,
    pub zoom_reset: char,
    pub select_all: char,
    pub select_none: char,
    pub search: char,
    pub fold: char,
    pub fold_all: char,
    pub diff_only: char,
    pub mouse: char,
    pub refresh: char,
    pub help: char,
    pub quit: char,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            ema: 'e',
            xaxis: 'x',
            yaxis: 'y',
            rename: 'n',
            export_tsv: 't',
            export_png: 'g',
            copy_png: 'c',
            zoom_out: '-',
            zoom_in: '+',
            zoom_reset: '0',
            select_all: 'a',
            select_none: 'c',
            search: 'f',
            fold: 'z',
            fold_all: 'Z',
            diff_only: 'd',
            mouse: 'm',
            refresh: 'r',
            help: '?',
            quit: 'q',
        }
    }
}

pub fn parse_keybindings_toml(raw: &str) -> KeyBindings {
    let mut kb = KeyBindings::default();
    for line in raw.lines() {
        let trimmed = strip_toml_comment(line).trim();
        if trimmed.is_empty() || trimmed.starts_with('[') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = unquote_toml_str(v);
        let mut chars = val.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            continue;
        };
        match key {
            "ema" => kb.ema = ch,
            "xaxis" => kb.xaxis = ch,
            "yaxis" => kb.yaxis = ch,
            "rename" => kb.rename = ch,
            "export_tsv" => kb.export_tsv = ch,
            "export_png" => kb.export_png = ch,
            "copy_png" => kb.copy_png = ch,
            "zoom_out" => kb.zoom_out = ch,
            "zoom_in" => kb.zoom_in = ch,
            "zoom_reset" => kb.zoom_reset = ch,
            "select_all" => kb.select_all = ch,
            "select_none" => kb.select_none = ch,
            "search" => kb.search = ch,
            "fold" => kb.fold = ch,
            "fold_all" => kb.fold_all = ch,
            "diff_only" => kb.diff_only = ch,
            "mouse" => kb.mouse = ch,
            "refresh" => kb.refresh = ch,
            "help" => kb.help = ch,
            "quit" => kb.quit = ch,
            _ => {}
        }
    }
    kb
}

pub fn load_keybindings() -> KeyBindings {
    let Ok(raw) = fs::read_to_string(keybindings_path()) else {
        return KeyBindings::default();
    };
    parse_keybindings_toml(&raw)
}

pub fn format_keybindings_toml(kb: &KeyBindings) -> String {
    format!(
        "# tinytrack custom keybindings (~/.config/tinytrack/keybindings.toml)\n\
         # Edit any single-character shortcut below, then run `/keys reload` in tinytrack.\n\
         \n\
         # Plot & fullscreen actions\n\
         ema = \"{}\"\n\
         xaxis = \"{}\"\n\
         yaxis = \"{}\"\n\
         rename = \"{}\"\n\
         export_tsv = \"{}\"\n\
         export_png = \"{}\"\n\
         copy_png = \"{}\"\n\
         zoom_out = \"{}\"\n\
         zoom_in = \"{}\"\n\
         zoom_reset = \"{}\"\n\
         \n\
         # Workspace & runs\n\
         select_all = \"{}\"\n\
         select_none = \"{}\"\n\
         search = \"{}\"\n\
         fold = \"{}\"\n\
         fold_all = \"{}\"\n\
         diff_only = \"{}\"\n\
         \n\
         # General\n\
         mouse = \"{}\"\n\
         refresh = \"{}\"\n\
         help = \"{}\"\n\
         quit = \"{}\"\n",
        kb.ema,
        kb.xaxis,
        kb.yaxis,
        kb.rename,
        kb.export_tsv,
        kb.export_png,
        kb.copy_png,
        kb.zoom_out,
        kb.zoom_in,
        kb.zoom_reset,
        kb.select_all,
        kb.select_none,
        kb.search,
        kb.fold,
        kb.fold_all,
        kb.diff_only,
        kb.mouse,
        kb.refresh,
        kb.help,
        kb.quit,
    )
}

pub fn create_keybindings_template() -> io::Result<PathBuf> {
    let path = keybindings_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, format_keybindings_toml(&KeyBindings::default()))?;
    Ok(path)
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quote: Option<char> = None;
    let mut prev_bs = false;
    for (idx, c) in line.char_indices() {
        match in_quote {
            Some(q) => {
                if c == q && !prev_bs {
                    in_quote = None;
                }
                prev_bs = c == '\\' && !prev_bs;
            }
            None => match c {
                '"' | '\'' => {
                    in_quote = Some(c);
                    prev_bs = false;
                }
                '#' => return &line[..idx],
                _ => prev_bs = false,
            },
        }
    }
    line
}

fn unquote_toml_str(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// Pure-std TOML parser for flat custom theme files (`key = "val"`, `radius_px = 6`,
/// single/multi-line `palette = ["#...", ...]`, and `#` comments).
pub fn parse_theme_toml(raw: &str, fallback_name: &str) -> Option<Theme> {
    let mut theme = builtin_themes().into_iter().next()?;
    theme.name = fallback_name.to_string();
    let mut saw_color = false;
    let mut pending_key: Option<String> = None;
    let mut pending_val = String::new();

    let apply_kv = |theme: &mut Theme, saw_color: &mut bool, k: &str, v: &str| {
        let s = unquote_toml_str(v);
        match k {
            "name" if !s.is_empty() => theme.name = s,
            "bg" => {
                theme.bg = s;
                *saw_color = true;
            }
            "fg" => {
                theme.fg = s;
                *saw_color = true;
            }
            "muted" => theme.muted = s,
            "border" => theme.border = s,
            "accent" => theme.accent = s,
            "surface" if !s.is_empty() => theme.surface = Some(s),
            "surface_focus" if !s.is_empty() => theme.surface_focus = Some(s),
            "row_highlight" if !s.is_empty() => theme.row_highlight = Some(s),
            "filter_accent" if !s.is_empty() => theme.filter_accent = Some(s),
            "font" if !s.is_empty() => theme.font = s,
            "plot_font" if !s.is_empty() => theme.plot_font = s,
            "radius_px" => {
                if let Ok(r) = s.parse::<u8>() {
                    theme.radius_px = r;
                }
            }
            "palette" => {
                let inner = v.trim().trim_start_matches('[').trim_end_matches(']');
                let cols: Vec<String> = inner
                    .split(',')
                    .map(unquote_toml_str)
                    .filter(|c| !c.is_empty())
                    .collect();
                if !cols.is_empty() {
                    theme.palette = cols;
                }
            }
            _ => {}
        }
    };

    for raw_line in raw.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(ref k) = pending_key {
            pending_val.push(' ');
            pending_val.push_str(line);
            if line.contains(']') {
                apply_kv(&mut theme, &mut saw_color, k, &pending_val);
                pending_key = None;
                pending_val.clear();
            }
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if v.starts_with('[') && !v.contains(']') {
                pending_key = Some(k.to_string());
                pending_val = v.to_string();
            } else {
                apply_kv(&mut theme, &mut saw_color, k, v);
            }
        }
    }
    if let Some(k) = pending_key {
        apply_kv(&mut theme, &mut saw_color, &k, &pending_val);
    }

    saw_color.then_some(theme)
}

pub fn create_theme_template(name: &str, base: &Theme, as_json: bool) -> io::Result<PathBuf> {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    if clean.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "theme name cannot be empty"));
    }
    let dir = themes_dir();
    fs::create_dir_all(&dir)?;
    let ext = if as_json { "json" } else { "toml" };
    let path = dir.join(format!("{clean}.{ext}"));

    let mut t = base.clone();
    t.name = clean.clone();

    let content = if as_json {
        let json = serde_json::to_string_pretty(&t)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        format!("{json}\n")
    } else {
        let pal_lines = t
            .palette
            .iter()
            .map(|c| format!("  \"{c}\","))
            .collect::<Vec<_>>()
            .join("\n");
        let opt_line = |key: &str, val: &Option<String>, example: &str| match val {
            Some(v) => format!("{key} = \"{v}\""),
            None => format!("# {key} = \"{example}\""),
        };
        format!(
            "# tinytrack custom theme\n\
             name = \"{}\"\n\
             bg = \"{}\"\n\
             fg = \"{}\"\n\
             muted = \"{}\"\n\
             border = \"{}\"\n\
             accent = \"{}\"\n\
             \n\
             # Optional fine-grained TUI surface overrides:\n\
             {}\n\
             {}\n\
             {}\n\
             {}\n\
             \n\
             radius_px = {}\n\
             palette = [\n{}\n]\n",
            t.name,
            t.bg,
            t.fg,
            t.muted,
            t.border,
            t.accent,
            opt_line("surface", &t.surface, "#161a22"),
            opt_line("surface_focus", &t.surface_focus, "#1c222d"),
            opt_line("row_highlight", &t.row_highlight, "#222938"),
            opt_line("filter_accent", &t.filter_accent, "#e5a54b"),
            t.radius_px,
            pal_lines,
        )
    };
    fs::write(&path, content)?;
    Ok(path)
}

fn load_themes_from_dir(dir: &Path, out: &mut Vec<Theme>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("json" | "toml")
            )
        })
        .collect();
    paths.sort();

    for path in paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom");
        let parsed = match path.extension().and_then(|s| s.to_str()) {
            Some("toml") => parse_theme_toml(&raw, stem),
            _ => serde_json::from_str::<Theme>(&raw).ok(),
        };
        let Some(mut theme) = parsed else {
            continue;
        };
        if theme.name.trim().is_empty() {
            theme.name = stem.to_string();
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
    use std::collections::HashSet;

    #[test]
    fn builtin_themes_present_and_unique_palettes() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 36);
        assert_eq!(themes[0].name, "midnight");
        assert_eq!(UserConfig::default().theme, "midnight");
        assert_eq!(get_theme("nonexistent-theme").name, "midnight");

        let mut unique_names = HashSet::new();
        let mut unique_palettes = HashSet::new();
        for t in &themes {
            assert!(unique_names.insert(t.name.clone()), "duplicate theme {}", t.name);
            assert!(
                t.palette.len() >= 12,
                "theme {} has only {} palette colors",
                t.name,
                t.palette.len()
            );
            assert!(
                unique_palettes.insert(t.palette.clone()),
                "theme {} shares a duplicate palette",
                t.name
            );
            assert!(parse_hex_rgb(&t.bg).is_some(), "bad bg in {}", t.name);
            assert!(parse_hex_rgb(&t.fg).is_some(), "bad fg in {}", t.name);
            for hex in &t.palette {
                assert!(parse_hex_rgb(hex).is_some(), "bad palette hex {hex} in {}", t.name);
            }
        }
        assert_eq!(unique_palettes.len(), 36);

        assert_eq!(LineStyle::for_index(0, 12), LineStyle::Solid);
        assert_eq!(LineStyle::for_index(12, 12), LineStyle::Dashed);
        assert_eq!(LineStyle::for_index(24, 12), LineStyle::Dotted);
        assert_eq!(LineStyle::for_index(36, 12), LineStyle::DashDot);
        assert_eq!(LineStyle::Dashed.svg_dasharray(), Some("7,4"));
    }

    #[test]
    fn standalone_palettes_and_resolution() {
        let presets = builtin_palettes();
        assert_eq!(presets.len(), 9);
        let midnight = get_theme("midnight");
        assert_eq!(resolve_palette(&midnight, None), midnight.palette);
        assert_eq!(resolve_palette(&midnight, Some("theme")), midnight.palette);
        let viridis = resolve_palette(&midnight, Some("viridis"));
        assert_eq!(viridis.len(), 12);
        assert_ne!(viridis, midnight.palette);
        let nord = get_theme("nord");
        assert_eq!(resolve_palette(&midnight, Some("nord")), nord.palette);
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
        assert_eq!(list.len(), 36);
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

    #[test]
    fn parse_toml_theme_and_create_template() {
        let raw = r##"
# Custom studio theme
name = "studio-dark"
bg = "#101216"
fg = "#eef2f6"
muted = "#8892a0"
border = "#282e38"
accent = "#38bdf8"
surface = "#151821"
surface_focus = "#1c212e"
row_highlight = "#232a3a"
filter_accent = "#f59e0b"
radius_px = 4
palette = [
  "#38bdf8",
  "#fb923c", # warm orange
  "#34d399",
]
"##;
        let t = parse_theme_toml(raw, "fallback").unwrap();
        assert_eq!(t.name, "studio-dark");
        assert_eq!(t.bg, "#101216");
        assert_eq!(t.surface.as_deref(), Some("#151821"));
        assert_eq!(t.surface_focus.as_deref(), Some("#1c212e"));
        assert_eq!(t.row_highlight.as_deref(), Some("#232a3a"));
        assert_eq!(t.filter_accent.as_deref(), Some("#f59e0b"));
        assert_eq!(t.radius_px, 4);
        assert_eq!(t.palette, vec!["#38bdf8", "#fb923c", "#34d399"]);

        // Test loading both .toml and .json from a temp dir
        let dir = env::temp_dir().join(format!("tinytrack-toml-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("studio-dark.toml"), raw).unwrap();
        let mut list = builtin_themes();
        load_themes_from_dir(&dir, &mut list);
        assert!(list.iter().any(|x| x.name == "studio-dark"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keybindings_toml_roundtrip() {
        let def = KeyBindings::default();
        let tmpl = format_keybindings_toml(&def);
        assert_eq!(parse_keybindings_toml(&tmpl), def);

        let custom = r#"
            # Custom shortcuts
            [plot]
            ema = "E"
            zoom_out = "u"
            zoom_in = "i"
            copy_png = "y" # inline comment
            unknown_key = "k"
            invalid_multi = "ab"
            quit = "Q"
        "#;
        let parsed = parse_keybindings_toml(custom);
        assert_eq!(parsed.ema, 'E');
        assert_eq!(parsed.zoom_out, 'u');
        assert_eq!(parsed.zoom_in, 'i');
        assert_eq!(parsed.copy_png, 'y');
        assert_eq!(parsed.quit, 'Q');
        assert_eq!(parsed.xaxis, def.xaxis);
        assert_eq!(parsed.refresh, def.refresh);
    }

    #[test]
    fn cache_root_dir_precedence_and_tilde_expansion() {
        let home = Some("/Users/alice");
        // 1. TINYTRACK_CACHE_DIR beats UserConfig.cache_dir, XDG_CACHE_HOME, and HOME
        assert_eq!(
            resolve_cache_root_dir(
                Some("~/fast-cache/tt"),
                Some("/mnt/cfg-cache"),
                Some("/mnt/xdg"),
                home,
            ),
            PathBuf::from("/Users/alice/fast-cache/tt")
        );
        // 2. UserConfig.cache_dir beats XDG_CACHE_HOME and HOME (with ~/ expansion)
        assert_eq!(
            resolve_cache_root_dir(None, Some("~/custom-tt"), Some("/mnt/xdg"), home),
            PathBuf::from("/Users/alice/custom-tt")
        );
        // 3. XDG_CACHE_HOME beats default HOME/.cache/tinytrack
        assert_eq!(
            resolve_cache_root_dir(Some("  "), None, Some("/var/cache"), home),
            PathBuf::from("/var/cache/tinytrack")
        );
        // 4. Default HOME/.cache/tinytrack
        assert_eq!(
            resolve_cache_root_dir(None, None, None, home),
            PathBuf::from("/Users/alice/.cache/tinytrack")
        );
        // 5. Fallback when HOME is unset
        assert_eq!(
            resolve_cache_root_dir(None, None, None, None),
            env::temp_dir().join("tinytrack-cache")
        );
    }

    #[test]
    fn line_width_serde_and_clamping() {
        let mut cfg = UserConfig::default();
        assert_eq!(cfg.effective_line_width(), 1.0);
        let json_default = serde_json::to_string(&cfg).unwrap();
        assert!(!json_default.contains("line_width"));

        cfg.line_width = Some(1.5);
        let json = serde_json::to_string(&cfg).unwrap();
        let back: UserConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.line_width, Some(1.5));
        assert_eq!(back.effective_line_width(), 1.5);

        cfg.line_width = Some(0.1);
        assert_eq!(cfg.effective_line_width(), 0.4);
        cfg.line_width = Some(9.0);
        assert_eq!(cfg.effective_line_width(), 3.0);
        cfg.line_width = Some(f32::NAN);
        assert_eq!(cfg.effective_line_width(), 1.0);
        cfg.line_width = Some(f32::INFINITY);
        assert_eq!(cfg.effective_line_width(), 1.0);
    }
}
