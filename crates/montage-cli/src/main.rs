//! Command-line interface for Montage (`info`, `new`, `preview`, `contact-sheet`, `export`, `ffmpeg`, `mcp setup`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use atelier_bridge::{McpSetupTarget, find_mcp_binary, setup_external_mcp};
use montage_core::{FrameRate, format_timecode};
use montage_media::{
    ExportFormat, ExportQuality, VideoCodec, VideoEncoder, detect_all_encoders, discover_ffmpeg,
    install_command,
};
use montage_session::{ExportOptions, RenderEngine, Session};
use montage_toolbox::montage_mcp_spec;

fn main() -> ExitCode {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "\
Montage CLI {}

Usage:
  montage-cli new <project.montage> [--name <title>]
  montage-cli info <project.montage>
  montage-cli preview <project.montage> <out.png> [--frame <n>] [--width <w>] [--height <h>]
  montage-cli contact-sheet <project.montage> <out.png> [--cols <c>] [--rows <r>]
  montage-cli export <project.montage> <out.mp4|mov|webm|mkv|gif> [--format <mp4|mov|webm|mkv|gif>] [--codec <h264|h265|prores|vp9|gif>] [--quality <low|medium|high|maximum>] [--fps <n>] [--width <w>] [--height <h>] [--encoder <name>]
  montage-cli ffmpeg
  montage-cli mcp setup [--check] [--all]
",
        env!("CARGO_PKG_VERSION")
    );
}

fn run(args: &[String]) -> Result<(), String> {
    match args[0].as_str() {
        "new" => cmd_new(&args[1..]),
        "info" => cmd_info(&args[1..]),
        "preview" => cmd_preview(&args[1..]),
        "contact-sheet" => cmd_contact_sheet(&args[1..]),
        "export" => cmd_export(&args[1..]),
        "ffmpeg" => cmd_ffmpeg(),
        "mcp" => cmd_mcp(&args[1..]),
        other => Err(format!("unknown subcommand: {other}")),
    }
}

fn cmd_new(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("missing output project path")?;
    let name = flag_value(args, "--name").unwrap_or_else(|| {
        Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into())
    });
    let mut session = Session::new(name);
    let saved = session.save_as(path).map_err(|e| e.to_string())?;
    println!("Created {}", saved.display());
    Ok(())
}

fn cmd_info(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("missing project path")?;
    let session = Session::open(path).map_err(|e| e.to_string())?;
    let p = session.project();
    println!("Project: {}", p.name);
    println!(
        "Canvas:  {}x{} @ {:.3} fps ({} Hz)",
        p.canvas.width,
        p.canvas.height,
        p.canvas.fps.to_f64(),
        p.canvas.sample_rate
    );
    println!(
        "Length:  {} frames ({})",
        p.duration_frames(),
        format_timecode(p.duration_frames(), p.canvas.fps)
    );
    println!("Assets:  {}", p.assets.len());
    for track in &p.tracks {
        println!(
            "Track {} ({:?}): {} clips [muted={}, hidden={}]",
            track.name,
            track.kind,
            track.clips.len(),
            track.muted,
            track.hidden
        );
    }
    Ok(())
}

fn cmd_preview(args: &[String]) -> Result<(), String> {
    let project_path = args.first().ok_or("missing project path")?;
    let out_path = args.get(1).ok_or("missing output png path")?;
    let frame: u64 = flag_value(args, "--frame")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let session = Session::open(project_path).map_err(|e| e.to_string())?;
    let p = session.project();
    let width: u32 = flag_value(args, "--width")
        .and_then(|v| v.parse().ok())
        .unwrap_or(p.canvas.width);
    let height: u32 = flag_value(args, "--height")
        .and_then(|v| v.parse().ok())
        .unwrap_or(p.canvas.height);

    let mut engine = RenderEngine::new(None);
    let png = engine
        .render_frame_png(p, frame, width, height)
        .map_err(|e| e.to_string())?;
    std::fs::write(out_path, png).map_err(|e| e.to_string())?;
    println!("Wrote frame {frame} ({width}x{height}) to {out_path}");
    Ok(())
}

fn cmd_contact_sheet(args: &[String]) -> Result<(), String> {
    let project_path = args.first().ok_or("missing project path")?;
    let out_path = args.get(1).ok_or("missing output png path")?;
    let cols: u32 = flag_value(args, "--cols")
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let rows: u32 = flag_value(args, "--rows")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);

    let session = Session::open(project_path).map_err(|e| e.to_string())?;
    let p = session.project();
    let end = p.duration_frames().saturating_sub(1);

    let mut engine = RenderEngine::new(None);
    let png = engine
        .render_contact_sheet_png(p, 0, end, cols, rows, 320)
        .map_err(|e| e.to_string())?;
    std::fs::write(out_path, png).map_err(|e| e.to_string())?;
    println!("Wrote {cols}x{rows} contact sheet to {out_path}");
    Ok(())
}

fn cmd_export(args: &[String]) -> Result<(), String> {
    let project_path = args.first().ok_or("missing project path")?;
    let out_path = args.get(1).ok_or("missing output video path")?;
    let format = flag_value(args, "--format")
        .map(|name| {
            ExportFormat::from_name(&name)
                .ok_or_else(|| format!("unknown format '{name}' (expected mp4, mov, webm, mkv, gif)"))
        })
        .transpose()?;
    let codec = flag_value(args, "--codec")
        .map(|name| {
            VideoCodec::from_name(&name)
                .ok_or_else(|| format!("unknown codec '{name}' (expected h264, h265, prores, vp9, gif)"))
        })
        .transpose()?;
    let quality = flag_value(args, "--quality")
        .map(|name| {
            ExportQuality::from_name(&name)
                .ok_or_else(|| format!("unknown quality '{name}' (expected low, medium, high, maximum)"))
        })
        .transpose()?
        .unwrap_or(ExportQuality::High);
    let fps = flag_value(args, "--fps")
        .map(|val| {
            val.parse::<u32>()
                .ok()
                .filter(|&v| v > 0)
                .map(|v| FrameRate::new(v, 1))
                .ok_or_else(|| format!("invalid fps '{val}'"))
        })
        .transpose()?;
    let width = flag_value(args, "--width").and_then(|v| v.parse().ok());
    let height = flag_value(args, "--height").and_then(|v| v.parse().ok());
    let encoder = flag_value(args, "--encoder")
        .map(|name| {
            VideoEncoder::from_name(&name)
                .ok_or_else(|| format!("unknown encoder '{name}'"))
        })
        .transpose()?;

    let session = Session::open(project_path).map_err(|e| e.to_string())?;
    let mut engine = RenderEngine::new(None);
    let options = ExportOptions {
        output_path: PathBuf::from(out_path),
        format,
        codec,
        quality,
        width,
        height,
        fps,
        encoder,
    };

    let report = engine
        .export_video(session.project(), &options, |cur, total| {
            if cur == total || cur % 30 == 0 {
                eprintln!("Exporting {cur}/{total} frames...");
            }
            true
        })
        .map_err(|e| e.to_string())?;

    println!(
        "Exported {} ({}, {}x{} @ {:.2} fps, {} frames, quality={}, encoder={})",
        report.output_path.display(),
        report.format.display_name(),
        report.width,
        report.height,
        report.fps.to_f64(),
        report.frames_written,
        report.quality.as_str(),
        report.encoder.ffmpeg_name()
    );
    Ok(())
}

fn cmd_ffmpeg() -> Result<(), String> {
    match discover_ffmpeg(None) {
        Ok(paths) => {
            println!("ffmpeg:  {}", paths.ffmpeg.display());
            println!("ffprobe: {}", paths.ffprobe.display());
            let encoders = detect_all_encoders(&paths);
            println!("Encoders:");
            for enc in encoders {
                println!("  - {} ({})", enc.ffmpeg_name(), enc.display_name());
            }
            Ok(())
        }
        Err(_) => {
            println!("ffmpeg not found on this system.");
            println!("Install with: {}", install_command());
            Ok(())
        }
    }
}

fn cmd_mcp(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("setup") {
        return Err("usage: montage-cli mcp setup [--check] [--all]".into());
    }
    let check_only = args.iter().any(|a| a == "--check");
    let include_uninstalled = args.iter().any(|a| a == "--all");

    let binary = find_mcp_binary("montage-mcp");
    let spec = montage_mcp_spec(binary);

    let outcomes = setup_external_mcp(
        McpSetupTarget::ALL,
        &spec,
        include_uninstalled,
        check_only,
    );
    for item in outcomes {
        println!(
            "[{}] {:?}: {}",
            item.target.display_name(),
            item.outcome,
            item.config_path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}
