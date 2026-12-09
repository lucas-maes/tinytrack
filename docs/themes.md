# Themes & User Options

`tinytrack` supports customizable themes across the interactive Terminal TUI and standalone SVG/PNG plot exports — no rebuild required.

## Built-in Themes

- **`midnight`** (default) — Matte-black (`#121212`), subtle `#2f2f2f` hairlines, crisp `#f0f0f0` ink, warm amber accents, vivid editorial curve palette
- **`paper`** — Warm paper white (`#fcfefb`), slate ink (`#3e4952`), hairline borders (`/theme paper`)
- **`terminal`** — High-contrast monochrome dark (`#0d0f12`)
- **`nord`** — Arctic slate blue (`#2e3440`)
- **`gruvbox`** — Warm retro dark (`#282828`)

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
  - `/theme` — list all built-in and custom themes
  - `/theme <name>` — live-preview and switch (`Tab` / `→` accepts ghost autocomplete)
  - `/config` — view current persisted options and custom themes path
  - `/set <key> <val>` — persist `theme`, `ema`, `sync_secs`, or `show_preempted` to `~/.config/tinytrack/config.json`
- **CLI**: `tt theme <name>`, `tt config`, `tt set <key> <val>`, and `tt export-plot <metric> --theme <name> --out plot.png`
