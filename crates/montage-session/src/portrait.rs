//! Standing character (立ち絵) compositor supporting YMM4 part folders, PSDTool `.psd` files,
//! VOICEVOX phoneme lip-sync, and deterministic automatic blinking.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use image::RgbaImage;
use montage_core::{LipSyncSpan, PortraitClip, PortraitRigKind, Vowel};
use psd::Psd;

use crate::error::SessionError;

/// Standard YMM4 "Moving Portrait" (動く立ち絵) layer stacking order from back to front.
const YMM_PART_ORDER: &[&str] = &["後", "体", "顔", "全", "髪", "眉", "目", "口", "他"];

/// Rendered RGBA8 portrait frame ready to submit to `wgpu`.
#[derive(Debug, Clone)]
pub struct PortraitFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data.
    pub rgba: Vec<u8>,
}

/// Inspection summary returned to AI agents or UI for choosing expressions and parts.
#[derive(Debug, Clone)]
pub struct PortraitRigInfo {
    /// Format label (`"ymm_folder"`, `"psd_file"`, or `"static_image"`).
    pub format: &'static str,
    /// Canvas width in pixels, if known.
    pub width: u32,
    /// Canvas height in pixels, if known.
    pub height: u32,
    /// Map of part/group name to available option/layer names.
    pub groups: BTreeMap<String, Vec<String>>,
}

struct CachedPsdLayer {
    name: String,
    group_path: String,
    visible_default: bool,
    exclusive: bool,
    always_on: bool,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

struct CachedPsd {
    width: u32,
    height: u32,
    layers: Vec<CachedPsdLayer>,
}

/// Stateful portrait asset cache and frame composer for YMM4 folders, `.psd` files, and static images.
#[derive(Default)]
pub struct PortraitComposer {
    image_cache: HashMap<PathBuf, RgbaImage>,
    psd_cache: HashMap<PathBuf, CachedPsd>,
    composed_cache: HashMap<String, PortraitFrame>,
}

impl PortraitComposer {
    /// Creates an empty portrait composer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all cached source assets and composed frames.
    pub fn clear(&mut self) {
        self.image_cache.clear();
        self.psd_cache.clear();
        self.composed_cache.clear();
    }

    /// Inspects a YMM4 folder, `.psd` file, or static image and returns its available part/layer groups.
    pub fn inspect_rig(&mut self, rig: &PortraitRigKind) -> Result<PortraitRigInfo, SessionError> {
        match rig {
            PortraitRigKind::StaticImage { path } => {
                let img = self.load_image(path)?;
                Ok(PortraitRigInfo {
                    format: "static_image",
                    width: img.width(),
                    height: img.height(),
                    groups: BTreeMap::new(),
                })
            }
            PortraitRigKind::YmmFolder { root_dir } => {
                let mut groups = BTreeMap::new();
                let mut width = 0u32;
                let mut height = 0u32;

                let entries = std::fs::read_dir(root_dir).map_err(|e| {
                    SessionError::Media(format!(
                        "failed to read YMM folder {}: {e}",
                        root_dir.display()
                    ))
                })?;
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let part_name = entry.file_name().to_string_lossy().into_owned();
                    let mut files = Vec::new();
                    if let Ok(sub) = std::fs::read_dir(&path) {
                        for f in sub.flatten() {
                            let fp = f.path();
                            if fp
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(|s| s.eq_ignore_ascii_case("png"))
                                .unwrap_or(false)
                            {
                                if width == 0
                                    && let Ok((w, h)) = image::image_dimensions(&fp)
                                {
                                    width = w;
                                    height = h;
                                }
                                if let Some(stem) = fp.file_stem().and_then(|s| s.to_str()) {
                                    files.push(stem.to_string());
                                }
                            }
                        }
                    }
                    files.sort();
                    if !files.is_empty() {
                        groups.insert(part_name, files);
                    }
                }
                Ok(PortraitRigInfo {
                    format: "ymm_folder",
                    width,
                    height,
                    groups,
                })
            }
            PortraitRigKind::PsdFile { path } => {
                let psd = self.load_psd(path)?;
                let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for layer in &psd.layers {
                    let key = if layer.group_path.is_empty() {
                        "(root)".to_string()
                    } else {
                        layer.group_path.clone()
                    };
                    groups.entry(key).or_default().push(layer.name.clone());
                }
                Ok(PortraitRigInfo {
                    format: "psd_file",
                    width: psd.width,
                    height: psd.height,
                    groups,
                })
            }
        }
    }

    /// Renders a [`PortraitClip`] at `local_secs` (seconds from clip start) with lip-sync and blinking.
    pub fn render_portrait(
        &mut self,
        clip_id: &str,
        portrait: &PortraitClip,
        local_secs: f64,
    ) -> Result<PortraitFrame, SessionError> {
        let (vowel, openness) = eval_lip_sync(&portrait.lip_sync, local_secs);
        let blink_stage = if portrait.blink_enabled {
            eval_blink_stage(clip_id, local_secs, portrait.blink_interval_secs)
        } else {
            0
        };

        let cache_key = format!(
            "{:?}|{:?}|{:?}|{:?}|{:.2}|{}",
            portrait.rig,
            portrait.expression.parts,
            portrait.expression.enable_layers,
            vowel,
            openness,
            blink_stage
        );
        if let Some(cached) = self.composed_cache.get(&cache_key) {
            return Ok(cached.clone());
        }

        let frame = match &portrait.rig {
            PortraitRigKind::StaticImage { path } => {
                let img = self.load_image(path)?;
                PortraitFrame {
                    width: img.width(),
                    height: img.height(),
                    rgba: img.as_raw().clone(),
                }
            }
            PortraitRigKind::YmmFolder { root_dir } => self.render_ymm_folder(
                root_dir,
                &portrait.expression.parts,
                vowel,
                openness,
                blink_stage,
            )?,
            PortraitRigKind::PsdFile { path } => self.render_psd(
                path,
                &portrait.expression.parts,
                &portrait.expression.enable_layers,
                vowel,
                openness,
                blink_stage,
            )?,
        };

        if self.composed_cache.len() > 128 {
            self.composed_cache.clear();
        }
        self.composed_cache.insert(cache_key, frame.clone());
        Ok(frame)
    }

    fn load_image(&mut self, path: &Path) -> Result<&RgbaImage, SessionError> {
        if !self.image_cache.contains_key(path) {
            let img = image::open(path)
                .map_err(|e| {
                    SessionError::Media(format!("failed to load {}: {e}", path.display()))
                })?
                .to_rgba8();
            self.image_cache.insert(path.to_path_buf(), img);
        }
        Ok(self.image_cache.get(path).expect("just inserted"))
    }

    fn load_psd(&mut self, path: &Path) -> Result<&CachedPsd, SessionError> {
        if !self.psd_cache.contains_key(path) {
            let bytes = std::fs::read(path).map_err(|e| {
                SessionError::Media(format!("failed to read PSD {}: {e}", path.display()))
            })?;
            let parsed = Psd::from_bytes(&bytes).map_err(|e| {
                SessionError::Media(format!("failed to parse PSD {}: {e:?}", path.display()))
            })?;

            let width = parsed.width();
            let height = parsed.height();

            // Map group IDs to their display paths so each layer knows its parent group.
            let mut group_names: HashMap<u32, String> = HashMap::new();
            for (gid, group) in parsed.groups() {
                group_names.insert(*gid, group.name().to_string());
            }

            let mut layers = Vec::new();
            // `psd` stores layers top-to-bottom; iterate in reverse so we composite bottom-to-top.
            for layer in parsed.layers().iter().rev() {
                let raw_name = layer.name().to_string();
                let exclusive = raw_name.starts_with('*');
                let always_on = raw_name.starts_with('!');
                let group_path = layer
                    .parent_id()
                    .and_then(|gid| group_names.get(&gid))
                    .cloned()
                    .unwrap_or_default();

                let l_w = (layer.layer_right() - layer.layer_left()).max(0) as u32;
                let l_h = (layer.layer_bottom() - layer.layer_top()).max(0) as u32;
                if l_w == 0 || l_h == 0 {
                    continue;
                }
                let rgba = layer.rgba();
                if rgba.len() != (l_w as usize) * (l_h as usize) * 4 {
                    continue;
                }

                layers.push(CachedPsdLayer {
                    name: raw_name,
                    group_path,
                    visible_default: layer.visible(),
                    exclusive,
                    always_on,
                    left: layer.layer_left(),
                    top: layer.layer_top(),
                    width: l_w,
                    height: l_h,
                    rgba,
                });
            }

            self.psd_cache.insert(
                path.to_path_buf(),
                CachedPsd {
                    width,
                    height,
                    layers,
                },
            );
        }
        Ok(self.psd_cache.get(path).expect("just inserted"))
    }

    fn render_ymm_folder(
        &mut self,
        root_dir: &Path,
        parts_override: &BTreeMap<String, String>,
        vowel: Vowel,
        openness: f32,
        blink_stage: u8,
    ) -> Result<PortraitFrame, SessionError> {
        let mut selected_paths = Vec::new();

        // Collect known YMM4 part folders in standard back-to-front order.
        for &part_name in YMM_PART_ORDER {
            let dir = root_dir.join(part_name);
            if !dir.is_dir() {
                continue;
            }
            let base = parts_override
                .get(part_name)
                .map(String::as_str)
                .unwrap_or("00");

            let chosen = match part_name {
                "口" => pick_ymm_mouth(&dir, base, vowel, openness),
                "目" => pick_ymm_eye(&dir, base, blink_stage),
                _ => pick_ymm_base(&dir, base),
            };
            if let Some(p) = chosen {
                selected_paths.push(p);
            }
        }

        if selected_paths.is_empty() {
            return Err(SessionError::Media(format!(
                "no PNG parts found in YMM folder {}",
                root_dir.display()
            )));
        }

        // Determine canvas size from the first part image and alpha-composite all parts.
        let (width, height) = {
            let first = self.load_image(&selected_paths[0])?;
            (first.width(), first.height())
        };
        let mut canvas = vec![0u8; (width as usize) * (height as usize) * 4];

        for p in selected_paths {
            let img = self.load_image(&p)?.clone();
            alpha_blit(
                &mut canvas,
                width,
                height,
                img.as_raw(),
                0,
                0,
                img.width(),
                img.height(),
            );
        }

        Ok(PortraitFrame {
            width,
            height,
            rgba: canvas,
        })
    }

    fn render_psd(
        &mut self,
        path: &Path,
        parts_override: &BTreeMap<String, String>,
        enable_layers: &[String],
        vowel: Vowel,
        openness: f32,
        blink_stage: u8,
    ) -> Result<PortraitFrame, SessionError> {
        let psd = self.load_psd(path)?;
        let width = psd.width.max(1);
        let height = psd.height.max(1);

        // Determine per-group exclusive override (from expression, lip-sync, or blink).
        let mut group_selected: HashMap<String, usize> = HashMap::new();
        let mut groups_by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, layer) in psd.layers.iter().enumerate() {
            groups_by_name
                .entry(layer.group_path.clone())
                .or_default()
                .push(idx);
        }

        for (group_name, indices) in &groups_by_name {
            // Explicit user/AI expression override for this group.
            if let Some((_, want)) = parts_override
                .iter()
                .find(|(k, _)| group_name.contains(k.as_str()))
                && let Some(&matched) = indices
                    .iter()
                    .find(|&&i| psd.layers[i].name.contains(want.as_str()))
            {
                group_selected.insert(group_name.clone(), matched);
                continue;
            }

            // Automatic lip-sync on mouth group.
            if group_name.contains("口")
                && let Some(matched) = pick_psd_mouth_layer(psd, indices, vowel, openness)
            {
                group_selected.insert(group_name.clone(), matched);
                continue;
            }

            // Automatic blink on eye group.
            if group_name.contains("目")
                && blink_stage > 0
                && let Some(matched) = pick_psd_blink_layer(psd, indices, blink_stage)
            {
                group_selected.insert(group_name.clone(), matched);
            }
        }

        let mut canvas = vec![0u8; (width as usize) * (height as usize) * 4];
        for (idx, layer) in psd.layers.iter().enumerate() {
            let forced_on = enable_layers
                .iter()
                .any(|e| layer.name.contains(e.as_str()));
            let visible = if layer.always_on || forced_on {
                true
            } else if let Some(&chosen) = group_selected.get(&layer.group_path) {
                if layer.exclusive || group_name_is_part(&layer.group_path) {
                    idx == chosen
                } else {
                    layer.visible_default
                }
            } else {
                layer.visible_default
            };

            if visible {
                alpha_blit(
                    &mut canvas,
                    width,
                    height,
                    &layer.rgba,
                    layer.left,
                    layer.top,
                    layer.width,
                    layer.height,
                );
            }
        }

        Ok(PortraitFrame {
            width,
            height,
            rgba: canvas,
        })
    }
}

fn group_name_is_part(group: &str) -> bool {
    group.contains("口") || group.contains("目") || group.contains("眉")
}

/// Evaluates the active vowel and openness at `local_secs` within a clip.
pub fn eval_lip_sync(spans: &[LipSyncSpan], local_secs: f64) -> (Vowel, f32) {
    for span in spans {
        if local_secs >= span.start_secs && local_secs < span.end_secs {
            return (span.vowel, span.openness);
        }
    }
    (Vowel::Silence, 0.0)
}

/// Deterministic automatic blink stage (`0` = open, `1` = half-closed, `2` = closed).
pub fn eval_blink_stage(clip_id: &str, local_secs: f64, interval_secs: f32) -> u8 {
    let interval = f64::from(interval_secs.clamp(1.2, 12.0));
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    clip_id.hash(&mut hasher);
    let phase_offset = (hasher.finish() % 1000) as f64 / 1000.0 * interval;
    let t = (local_secs + phase_offset) % interval;
    if t < 0.04 {
        1
    } else if t < 0.11 {
        2
    } else if t < 0.15 {
        1
    } else {
        0
    }
}

fn pick_ymm_base(dir: &Path, base: &str) -> Option<PathBuf> {
    let exact = dir.join(format!("{base}.png"));
    if exact.is_file() {
        return Some(exact);
    }
    let zero = dir.join("00.png");
    if zero.is_file() {
        return Some(zero);
    }
    first_png_in_dir(dir)
}

fn pick_ymm_mouth(dir: &Path, base: &str, vowel: Vowel, openness: f32) -> Option<PathBuf> {
    // 1. Check for vowel-named sprites (e.g., `あ.png`, `い.png`, `う.png`, `え.png`, `お.png`).
    let vowel_jp = match vowel {
        Vowel::A => Some("あ"),
        Vowel::I => Some("い"),
        Vowel::U => Some("う"),
        Vowel::E => Some("え"),
        Vowel::O => Some("お"),
        Vowel::N | Vowel::Silence => None,
    };
    if let Some(kana) = vowel_jp {
        for cand in [format!("{kana}.png"), format!("{base}_{kana}.png")] {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // 2. Fall back to YMM4 animation sequence: `00.png` (closed), `00.0.png`, `00.1.png`, ...
    let seq = collect_ymm_sequence(dir, base);
    if seq.is_empty() {
        return pick_ymm_base(dir, base);
    }
    if openness <= 0.05 || seq.len() == 1 {
        return Some(seq[0].clone());
    }
    let idx = ((openness * (seq.len() - 1) as f32).round() as usize).min(seq.len() - 1);
    Some(seq[idx].clone())
}

fn pick_ymm_eye(dir: &Path, base: &str, blink_stage: u8) -> Option<PathBuf> {
    let seq = collect_ymm_sequence(dir, base);
    if seq.is_empty() {
        return pick_ymm_base(dir, base);
    }
    let idx = match blink_stage {
        0 => 0,
        1 => (seq.len() / 2).min(seq.len() - 1),
        _ => seq.len() - 1,
    };
    Some(seq[idx].clone())
}

fn collect_ymm_sequence(dir: &Path, base: &str) -> Vec<PathBuf> {
    let mut seq = Vec::new();
    let main_file = dir.join(format!("{base}.png"));
    if main_file.is_file() {
        seq.push(main_file);
    }
    for i in 0..8 {
        let sub = dir.join(format!("{base}.{i}.png"));
        if sub.is_file() {
            seq.push(sub);
        } else if i > 0 {
            break;
        }
    }
    seq
}

fn first_png_in_dir(dir: &Path) -> Option<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|s| s.eq_ignore_ascii_case("png"))
                .unwrap_or(false)
        })
        .collect();
    paths.sort();
    paths.into_iter().next()
}

fn pick_psd_mouth_layer(
    psd: &CachedPsd,
    indices: &[usize],
    vowel: Vowel,
    openness: f32,
) -> Option<usize> {
    let keywords: &[&str] = match vowel {
        Vowel::Silence | Vowel::N => &["閉じ", "むふ", "ほほえみ", "閉", "ん"],
        Vowel::A => &["あ", "ほあ", "わあ", "開"],
        Vowel::I => &["い", "にっこり", "えへ"],
        Vowel::U => &["う", "お", "むー"],
        Vowel::E => &["え", "あ", "開"],
        Vowel::O => &["お", "ほあ", "開"],
    };
    for kw in keywords {
        if let Some(&idx) = indices.iter().find(|&&i| psd.layers[i].name.contains(kw)) {
            return Some(idx);
        }
    }
    if openness > 0.2 {
        indices
            .iter()
            .copied()
            .find(|&i| !psd.layers[i].visible_default)
            .or_else(|| indices.first().copied())
    } else {
        indices
            .iter()
            .copied()
            .find(|&i| psd.layers[i].visible_default)
            .or_else(|| indices.first().copied())
    }
}

fn pick_psd_blink_layer(psd: &CachedPsd, indices: &[usize], blink_stage: u8) -> Option<usize> {
    let keywords: &[&str] = if blink_stage >= 2 {
        &["閉じ", "つむり", "目閉じ", "閉"]
    } else {
        &["半目", "ジト", "閉じ"]
    };
    for kw in keywords {
        if let Some(&idx) = indices.iter().find(|&&i| psd.layers[i].name.contains(kw)) {
            return Some(idx);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn alpha_blit(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    offset_x: i32,
    offset_y: i32,
    src_w: u32,
    src_h: u32,
) {
    let dw = dst_w as i32;
    let dh = dst_h as i32;
    for sy in 0..src_h {
        let dy = offset_y + sy as i32;
        if dy < 0 || dy >= dh {
            continue;
        }
        for sx in 0..src_w {
            let dx = offset_x + sx as i32;
            if dx < 0 || dx >= dw {
                continue;
            }
            let si = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
            let sa = f32::from(src[si + 3]) / 255.0;
            if sa <= 0.0 {
                continue;
            }
            let di = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
            let da = f32::from(dst[di + 3]) / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                continue;
            }
            let blend = |sc: u8, dc: u8| -> u8 {
                let s = f32::from(sc) / 255.0;
                let d = f32::from(dc) / 255.0;
                ((s * sa + d * da * (1.0 - sa)) / out_a * 255.0)
                    .clamp(0.0, 255.0)
                    .round() as u8
            };
            dst[di] = blend(src[si], dst[di]);
            dst[di + 1] = blend(src[si + 1], dst[di + 1]);
            dst[di + 2] = blend(src[si + 2], dst[di + 2]);
            dst[di + 3] = (out_a * 255.0).clamp(0.0, 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use montage_core::{CharacterId, PortraitExpression};

    #[test]
    fn composes_ymm_folder_with_lip_sync_and_blink() {
        let root = std::env::temp_dir().join(format!("montage-ymm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("体")).unwrap();
        std::fs::create_dir_all(root.join("目")).unwrap();
        std::fs::create_dir_all(root.join("口")).unwrap();

        let save = |path: PathBuf, color: [u8; 4]| {
            let img: RgbaImage = ImageBuffer::from_pixel(16, 16, Rgba(color));
            img.save(path).unwrap();
        };
        save(root.join("体/00.png"), [100, 100, 100, 255]);
        save(root.join("目/00.png"), [0, 0, 255, 128]);
        save(root.join("口/00.png"), [20, 20, 20, 255]); // closed
        save(root.join("口/00.1.png"), [255, 0, 0, 255]); // open

        let clip = PortraitClip {
            character_id: CharacterId::new(),
            rig: PortraitRigKind::YmmFolder {
                root_dir: root.clone(),
            },
            expression: PortraitExpression::default(),
            lip_sync: vec![LipSyncSpan {
                start_secs: 0.5,
                end_secs: 1.0,
                vowel: Vowel::A,
                openness: 1.0,
            }],
            blink_enabled: false,
            blink_interval_secs: 3.5,
        };

        let mut composer = PortraitComposer::new();
        let closed = composer.render_portrait("c1", &clip, 0.1).unwrap();
        let open = composer.render_portrait("c1", &clip, 0.7).unwrap();

        // At 0.1s mouth is closed (dark); at 0.7s mouth is open (red).
        assert_eq!(closed.rgba[0], 20);
        assert_eq!(open.rgba[0], 255);

        let info = composer.inspect_rig(&clip.rig).unwrap();
        assert_eq!(info.format, "ymm_folder");
        assert!(info.groups.contains_key("口"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
