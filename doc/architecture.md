# Montage Architecture

## Crate Layout

Montage follows a strictly one-way dependency hierarchy modeled after Auris Studio. Nothing below `montage-session` depends on any UI toolkit or async runtime.

```text
BACKEND (no UI dependency)
  crates/montage-core      Project model, RationalTime/FrameRate, clips, text overlays, effects
  crates/montage-media     System ffmpeg/ffprobe discovery, media probing, decoding, pipe encoding
  crates/montage-gpu       wgpu offscreen compositor, WGSL effect shader, cosmic-text rasterizer
  crates/montage-audio     Multi-track audio mixdown, WAV export, cpal preview player
  crates/montage-io        Atomic JSON `.montage` persistence and thumbnail cache
  crates/montage-i18n      Compiled localization tables via `atelier-i18n`
  crates/montage-session   Headless editing session, Undo/Redo stack, shared RenderEngine
  crates/montage-toolbox   AI agent tool catalog, JSON schemas, safety tiers, live bridge wire types

FRONTEND
  crates/montage-gpui      GPUI + Atelier (Glass) desktop application (`montage`)
  crates/montage-cli       Headless inspection, preview, export, and `mcp setup` (`montage-cli`)
  crates/montage-mcp       stdio MCP server (`montage-mcp` and `montage-mcp --live`)
```

## Rendering & Export Pipeline

- **WYSIWYG Compositing**: `montage-gpu::GpuCompositor` runs a single `wgpu` WGSL pipeline shared by desktop preview, AI visual tools (`preview_frame`, `contact_sheet`), and offline video export.
- **Text Overlays**: `montage-gpu::TextRasterizer` uses `cosmic-text` to shape and rasterize Unicode/CJK titles and subtitles against system fonts without any UI dependency.
- **System ffmpeg**: `montage-media` discovers `ffmpeg` / `ffprobe` from `PATH` and standard package-manager locations, selects the best available hardware or software H.264 encoder (`h264_nvenc`, `h264_videotoolbox`, `h264_mf`, `h264_vaapi`, `libx264`, `libopenh264`, `mpeg4`), pipes tightly packed RGBA frames to stdin, and muxes offline-mixed stereo audio.

## AI Agent Integration

Montage supports two agent workflows built on `atelier-bridge` and `atelier::terminal`:

1. **External GUI Agent Bridge (`montage-mcp --live`)**: The desktop app starts an authenticated loopback TCP server (`LoopbackServer`) and publishes its endpoint to `<config_dir>/montage/live-bridge.json`. External coding agents (Codex, Claude Desktop, Antigravity, OpenCode, T3 Code) call tools over MCP; every mutating edit lands on the desktop Undo stack.
2. **Embedded Agent Terminal (`atelier::terminal::TerminalView`)**: Launch coding-agent CLIs or a shell directly inside the Agent panel to collaborate live against the open timeline.

### Visual Feedback Tools

- `preview_frame`: Renders a timeline frame via `wgpu` and returns a PNG image block over MCP.
- `contact_sheet`: Renders a grid of evenly sampled frames across a range as a single PNG image block.

## Project File Format

Projects are stored as pretty-printed JSON files with the `.montage` extension (`serde_json` with `float_roundtrip`), written atomically via a temporary file rename.
