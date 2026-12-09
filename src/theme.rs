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
    vec![
        "#2563eb".into(),
        "#d95f36".into(),
        "#0d9488".into(),
        "#7c3aed".into(),
        "#ca8a04".into(),
        "#be185d".into(),
    ]
}

fn default_theme_name() -> String {
    "midnight".to_string()
}

fn default_sync_secs() -> u64 {
    3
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

pub fn builtin_themes() -> Vec<Theme> {
    vec![
        Theme {
            name: "midnight".into(),
            bg: "#111318".into(),
            fg: "#e4e7ec".into(),
            muted: "#8b95a5".into(),
            border: "#232730".into(),
            accent: "#60a5fa".into(),
            font: default_font(),
            plot_font: default_plot_font(),
            radius_px: 6,
            palette: vec![
                "#60a5fa".into(),
                "#f97316".into(),
                "#2dd4bf".into(),
                "#a78bfa".into(),
                "#facc15".into(),
                "#f472b6".into(),
            ],
        },
        Theme {
            name: "paper".into(),
            bg: "#fcfefb".into(),
            fg: "#3e4952".into(),
            muted: "#64707a".into(),
            border: "#e4e4e7".into(),
            accent: "#2563eb".into(),
            font: default_font(),
            plot_font: default_plot_font(),
            radius_px: 6,
            palette: default_palette(),
        },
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
            palette: vec![
                "#e2e8f0".into(),
                "#94a3b8".into(),
                "#38bdf8".into(),
                "#34d399".into(),
                "#fbbf24".into(),
                "#f87171".into(),
            ],
        },
        Theme {
            name: "nord".into(),
            bg: "#2e3440".into(),
            fg: "#eceff4".into(),
            muted: "#9aa5b8".into(),
            border: "#3b4252".into(),
            accent: "#88c0d0".into(),
            font: default_font(),
            plot_font: default_plot_font(),
            radius_px: 6,
            palette: vec![
                "#88c0d0".into(),
                "#bf616a".into(),
                "#a3be8c".into(),
                "#b48ead".into(),
                "#ebcb8b".into(),
                "#d08770".into(),
            ],
        },
        Theme {
            name: "gruvbox".into(),
            bg: "#282828".into(),
            fg: "#ebdbb2".into(),
            muted: "#a89984".into(),
            border: "#3c3836".into(),
            accent: "#fabd2f".into(),
            font: default_font(),
            plot_font: default_plot_font(),
            radius_px: 6,
            palette: vec![
                "#83a598".into(),
                "#fb4934".into(),
                "#b8bb26".into(),
                "#d3869b".into(),
                "#fabd2f".into(),
                "#fe8019".into(),
            ],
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
        let names: Vec<String> = builtin_themes().into_iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["midnight", "paper", "terminal", "nord", "gruvbox"]);
        assert_eq!(UserConfig::default().theme, "midnight");
        assert_eq!(get_theme("nonexistent-theme").name, "midnight");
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
        assert_eq!(list.len(), 5);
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
