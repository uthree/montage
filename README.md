# Montage

An AI-collaborative video editor built in Rust with GPUI, the [Atelier](https://github.com/uthree/atelier) design language, `wgpu` compositing, system `ffmpeg` encoding, and live MCP agent integration.

## Prerequisites

- Rust 1.100 or newer
- `ffmpeg` and `ffprobe` installed on your OS (Montage does not bundle `ffmpeg`):
  - macOS: `brew install ffmpeg`
  - Windows: `winget install --id Gyan.FFmpeg`
  - Linux: `sudo apt install ffmpeg`

## Build & Run

```bash
# Desktop application
cargo run

# Command-line interface
cargo run -p montage-cli -- --help

# Register live MCP bridge with installed coding agents
cargo run -p montage-cli -- mcp setup
```

For architecture, crate boundaries, and MCP tool details, see [doc/architecture.md](doc/architecture.md).

## License

Apache-2.0
