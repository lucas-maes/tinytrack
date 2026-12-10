# Themes & Plot Palettes

`tinytrack` ships with **36 iconic built-in themes** — every theme has its own bespoke **12-color** plot line palette — plus **9 standalone plot palette presets** and 10-line custom JSON themes.

## Built-in Themes (36)

- **Core & Grok CLI**: `midnight` *(default)*, `grok-night`, `grok-day`, `tokyo-night`, `tokyo-night-light`, `rose-pine-moon`, `rose-pine-dawn`, `oscura-midnight`, `vesper`
- **Claude Code**: `claude-dark`, `claude-light`, `dark-daltonized` *(Okabe-Ito CVD-safe)*, `light-daltonized` *(Okabe-Ito CVD-safe)*, `dark-ansi`, `light-ansi`
- **Catppuccin**: `catppuccin-mocha`, `catppuccin-macchiato`, `catppuccin-frappe`, `catppuccin-latte`
- **Developer Classics**: `kanagawa`, `everforest-dark`, `everforest-light`, `one-dark`, `github-dark`, `github-light`, `ayu-dark`, `ayu-mirage`, `dracula`, `monokai`, `solarized-dark`, `solarized-light`, `synthwave`, `nord`, `gruvbox`, `paper`, `terminal`

## Plot Line Palettes (`/palette` & `tt palette`)

Every theme starts with its own distinct 12-color curve palette, or you can override just the plot line colors independently with `/palette <name>` (live preview as you arrow through suggestions!) or `tt palette <name>`:

- **`theme`** — use the active theme's own 12-color palette (clears override)
- **`okabe-ito`** — Okabe-Ito colorblind-safe scientific palette
- **`viridis`** / **`plasma`** — perceptually uniform scientific colormaps
- **`tableau`** / **`pastel`** / **`neon`** / **`earth`** — curated editorial palettes
- **`mono`** — crisp grayscale steps paired with dash styles
- **Any theme name** — e.g. `/palette kanagawa` borrows Kanagawa's 12-color curve palette on top of your active theme

## 48 Distinct Run Styles (12 Colors × 4 Dash Styles)

When plotting more than 12 runs simultaneously, `tinytrack` automatically cycles across **4 line dash styles** (in Kitty Graphics terminal plots and standalone SVG/PNG exports):

- Runs `1–12`: `━` Solid
- Runs `13–24`: `┅` Dashed
- Runs `25–36`: `┈` Dotted
- Runs `37–48`: `╍` Dash-dot

## Create a Custom Theme (TOML or JSON)

Scaffold a ready-to-edit custom theme in `~/.config/tinytrack/themes/` with one command:

```bash
tt theme new my-theme          # creates ~/.config/tinytrack/themes/my-theme.toml
tt theme new my-theme --json   # or JSON format
```

You can also drop any `*.toml` or `*.json` file into `~/.config/tinytrack/themes/` (or `./themes/`). See [themes/catppuccin-latte.json](../themes/catppuccin-latte.json) for a JSON example:

```json
{
  "name": "my-theme",
  "bg": "#121212",
  "fg": "#f0f0f0",
  "muted": "#767676",
  "border": "#2f2f2f",
  "accent": "#60a5fa",
  "font": "Ubuntu, -apple-system, BlinkMacSystemFont, sans-serif",
  "plot_font": "DejaVu Sans, sans-serif",
  "radius_px": 6,
  "palette": ["#60a5fa", "#fb923c", "#2dd4bf", "#c084fc", "#facc15", "#f472b6"]
}
```

Any custom theme is discovered automatically on startup (a custom file with the same `name` overrides a built-in).

## Custom Keybindings (`keybindings.toml`)

Customize TUI hotkeys via `~/.config/tinytrack/keybindings.toml`:

```bash
tt keys init       # generates default ~/.config/tinytrack/keybindings.toml
tt keys            # inspect active bindings
```

Inside `tt`, run `/keys init` or `/keys reload` to apply edits without restarting, or `/vim on` (`tt vim on`) to enable Vim navigation (`h`/`j`/`k`/`l`, `G`, `Ctrl+d`/`Ctrl+u`, `:`).

## Switching Themes, Palettes & Options

- **Terminal TUI (`tt`)**:
  - `/theme [name]` — scrollable live-preview Theme Picker (`Tab`/`→` accepts ghost autocomplete)
  - `/palette [name]` — live-preview plot curve palette switcher (`Esc` restores, `Enter` saves)
  - `/linewidth [val|reset]` (alias `/lw`) — scale plot curve thickness live (`0.4`–`3.0`, default `1.0`, persisted as `"line_width"` in `~/.config/tinytrack/config.json`)
  - `/keys [init|reload]` — create or reload custom keybindings
  - `/vim [on|off]` — toggle Vim navigation
  - `/config` — view persisted options and custom themes path
  - `/set <key> <val>` — persist `theme`, `palette`, `ema`, `line_width`, `sync_secs`, `show_preempted`, `vim_keys`, or `cache_dir` to `~/.config/tinytrack/config.json`
- **CLI**: `tt theme <name>`, `tt palette <name>`, `tt keys [init]`, `tt vim [on|off]`, `tt config`, `tt set line_width <val|reset>` (or `--line-width <val>`), and `tt export-plot <metric> --theme <name> --out plot.png`
