# Themes & User Options

`tinytrack` ships with **22 built-in themes** inspired by Grok CLI, Claude Code, and OpenAI Codex / classic developer palettes, and supports custom JSON themes — no rebuild required.

## Built-in Themes (22)

- **Core & Grok CLI**: `midnight` *(default)*, `grok-night`, `grok-day`, `tokyo-night`, `rose-pine-moon`, `oscura-midnight`
- **Claude Code**: `claude-dark`, `claude-light`, `dark-daltonized` *(Okabe-Ito CVD-safe)*, `light-daltonized` *(Okabe-Ito CVD-safe)*, `dark-ansi`, `light-ansi`
- **Codex & Developer Classics**: `catppuccin-mocha`, `catppuccin-latte`, `dracula`, `monokai`, `solarized-dark`, `solarized-light`, `nord`, `gruvbox`, `paper`, `terminal`

## Multi-Run Palette (48 Distinct Styles)

Every built-in theme defines a curated **12-color** high-distinguishability `palette`. When plotting more than 12 runs simultaneously, `tinytrack` automatically cycles across **4 line dash styles** (both in Kitty Graphics terminal plots and standalone SVG/PNG exports), giving **12 colors × 4 styles = 48 distinct run styles**:

- Runs `1–12`: `━` Solid
- Runs `13–24`: `┅` Dashed
- Runs `25–36`: `┈` Dotted
- Runs `37–48`: `╍` Dash-dot

## Create a Custom Theme in 10 Lines

Drop any `*.json` file into `~/.config/tinytrack/themes/` (or `./themes/` in your project). See [themes/catppuccin-latte.json](../themes/catppuccin-latte.json) for a ready-to-copy example:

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

## Switching Themes & Persisting Options

- **Terminal TUI (`tt`)**:
  - `/theme` — open the scrollable live-preview Theme Picker (`↑`/`↓`/`PgUp`/`PgDn`/mouse wheel)
  - `/theme <name>` — switch directly (`Tab` / `→` accepts ghost autocomplete)
  - `/config` — view current persisted options and custom themes path
  - `/set <key> <val>` — persist `theme`, `ema`, `sync_secs`, or `show_preempted` to `~/.config/tinytrack/config.json`
- **CLI**: `tt theme <name>`, `tt config`, `tt set <key> <val>`, and `tt export-plot <metric> --theme <name> --out plot.png`
