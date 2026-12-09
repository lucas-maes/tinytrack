# Themes & User Options

`tinytrack` supports customizable themes across both the Web UI and interactive Terminal TUI — no rebuild required.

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
  "bg": "#fcfefb",
  "fg": "#3e4952",
  "muted": "#64707a",
  "border": "#e4e4e7",
  "accent": "#2563eb",
  "font": "Ubuntu, -apple-system, BlinkMacSystemFont, sans-serif",
  "plot_font": "DejaVu Sans, sans-serif",
  "radius_px": 6,
  "palette": ["#2563eb", "#d95f36", "#0d9488", "#7c3aed", "#ca8a04", "#be185d"]
}
```

Any custom theme is discovered automatically on startup (a custom file with the same `name` overrides a built-in).

## Switching Themes & Persisting Options

- **Web UI**: click the palette icon in the top toolbar to preview and switch themes live (`POST /api/theme`).
- **Terminal TUI (`tt`)**:
  - `/theme` — list all built-in and custom themes
  - `/theme <name>` — switch live (`Tab` autocompletes theme names)
  - `/config` — view current persisted options and custom themes path
  - `/set <key> <val>` — persist `theme`, `ema`, `sync_secs`, or `show_preempted` to `~/.config/tinytrack/config.json`
