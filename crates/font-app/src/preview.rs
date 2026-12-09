//! Exact-file, monochrome font previews. No font is registered or resolved by family name.
//!
//! Both shaping and outlines use the same bytes and TTC face index. Variable fonts use
//! their default axis values. COLR layers and bitmap/SVG-only glyphs return an
//! explicit error instead of a silently blank or substituted preview. The
//! horizontal layout supports ordinary Latin/CJK text and single-direction shaping;
//! it does not implement the Unicode bidirectional paragraph algorithm.

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use anyhow::{Context, Result, ensure};
use font_core::FontFace;
use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    ops::Range,
};

const WIDTH: u32 = 1100;
const PADDING: f32 = 28.0;
const MAX_HEIGHT: u32 = 4096;
const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_TEXT_CHARS: usize = 4096;
const MAX_GLYPHS: usize = 16_384;
const MAX_MASK_SIDE: usize = 1024;
const MAX_MASK_PIXELS: usize = 1024 * 1024;
const MAX_CACHED_MASK_PIXELS: usize = 16 * 1024 * 1024;
const MAX_OUTLINE_SEGMENTS: usize = 50_000;

/// Actual missing characters for the current preview text, never a font-wide claim.
/// Lists are unique and retain first occurrence order within the source text.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct GlyphCoverage {
    pub missing_chinese: Vec<char>,
    pub missing_english: Vec<char>,
    pub missing_other: Vec<char>,
}

impl GlyphCoverage {
    pub fn is_complete(&self) -> bool {
        self.missing_chinese.is_empty()
            && self.missing_english.is_empty()
            && self.missing_other.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    /// Top-to-bottom rows, tightly packed BGRA8, opaque alpha (255).
    /// For PNG encoding, swap channels 0 and 2 to obtain RGBA8 first.
    pub bgra: Vec<u8>,
    /// Number of shaped .notdef glyphs, each rendered as a visible warning box.
    pub missing_glyphs: usize,
    pub coverage: GlyphCoverage,
}

/// Render precisely `face.path` / `face.face_index`, never an installed namesake.
///
/// A nonempty SHA-256 must match the bytes read, so a replaced file cannot be
/// previewed or cached under the previously scanned version. Input limits are
/// errors, not silent text truncation or substitution. Font size is 8..=160 px.
/// Call from a worker thread: file reads, shaping and rasterization are synchronous.
pub fn render_preview(face: &FontFace, text: &str, size: f32, dark: bool) -> Result<PreviewImage> {
    render_file(face, text, size, dark)
}

/// Render a face from its exact on-disk path and optional scanned SHA-256.
pub fn render_file(face: &FontFace, text: &str, size: f32, dark: bool) -> Result<PreviewImage> {
    validate_text(text, size)?;
    let mut file = File::open(&face.path)
        .with_context(|| format!("无法读取预览字体：{}", face.path.display()))?;
    let metadata = file.metadata().context("无法读取字体文件大小")?;
    ensure!(metadata.is_file(), "预览路径不是字体文件");
    ensure!(
        metadata.len() <= MAX_FONT_BYTES,
        "字体文件超过 128 MiB 预览限制"
    );
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(metadata.len() as usize)
        .context("无法分配字体读取内存")?;
    bytes.resize(metadata.len() as usize, 0);
    file.read_exact(&mut bytes)
        .context("读取字体文件失败，文件可能已变化")?;
    let mut extra = [0_u8; 1];
    ensure!(
        file.read(&mut extra).context("检查字体文件完整性失败")? == 0,
        "读取期间字体文件已变化，请重新扫描"
    );
    if !face.sha256.is_empty() {
        ensure!(
            face.sha256.len() == 64 && face.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "字体 SHA-256 无效，请重新扫描"
        );
        let actual = format!("{:x}", Sha256::digest(&bytes));
        ensure!(
            actual.eq_ignore_ascii_case(&face.sha256),
            "字体文件已变化，请重新扫描后预览"
        );
    }
    render_bytes(&bytes, face.face_index, text, size, dark)
}

fn validate_text(text: &str, size: f32) -> Result<String> {
    ensure!(
        size.is_finite() && (8.0..=160.0).contains(&size),
        "字号必须在 8–160 px 之间"
    );
    ensure!(
        text.len() <= MAX_TEXT_BYTES && text.chars().count() <= MAX_TEXT_CHARS,
        "预览文字最多 4096 个字符、16 KiB"
    );
    ensure!(
        !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
        "预览文字包含不支持的控制字符"
    );
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    ensure!(
        normalized.len() <= MAX_TEXT_BYTES && normalized.chars().count() <= MAX_TEXT_CHARS,
        "展开制表符后的预览文字超过限制"
    );
    Ok(normalized)
}

#[derive(Clone, Debug)]
struct Glyph {
    id: u16,
    advance: f32,
    dx: f32,
    dy: f32,
}

#[derive(Debug)]
struct Cluster {
    glyphs: Vec<Glyph>,
    break_after: bool,
    whitespace: bool,
    prohibit_start: bool,
    prohibit_end: bool,
}

struct Mask {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    alpha: Vec<u8>,
}

#[derive(Default)]
struct Masks {
    glyphs: HashMap<u16, Mask>,
    pixels: usize,
}

impl Masks {
    fn ensure(&mut self, face: &rustybuzz::Face<'_>, id: u16, size: f32, scale: f32) -> Result<()> {
        if self.glyphs.contains_key(&id) {
            return Ok(());
        }
        let mask = if id == 0 {
            missing_mask(size)
        } else {
            rasterize(face, id, scale)?
        };
        self.pixels = self
            .pixels
            .checked_add(mask.alpha.len())
            .context("字形内存溢出")?;
        ensure!(
            self.pixels <= MAX_CACHED_MASK_PIXELS,
            "字形过于复杂，请减少预览文字或字号"
        );
        self.glyphs.insert(id, mask);
        Ok(())
    }
}

struct PlacedGlyph {
    id: u16,
    x: f32,
    y: f32,
}

/// Render exact bytes with the same validation and shaping as file previews.
pub fn render_bytes(
    bytes: &[u8],
    face_index: u32,
    text: &str,
    size: f32,
    dark: bool,
) -> Result<PreviewImage> {
    ensure!(
        bytes.len() <= MAX_FONT_BYTES as usize,
        "字体文件超过 128 MiB 预览限制"
    );
    let text = validate_text(text, size)?;
    let face = rustybuzz::Face::from_slice(bytes, face_index)
        .with_context(|| format!("无法解析指定字体 face {face_index}（不替换为其他 face）"))?;
    let tables = face.tables();
    ensure!(
        tables.glyf.is_some() || tables.cff.is_some() || tables.cff2.is_some(),
        "此字体只有位图或 SVG 字形，暂不支持精确轮廓预览"
    );
    let scale = size / face.units_per_em() as f32;
    let ascent = f32::from(face.ascender()) * scale;
    let descent = f32::from(face.descender()) * scale;
    let line_height =
        ((ascent - descent + f32::from(face.line_gap()) * scale).max(size * 1.35)).ceil();
    ensure!(
        line_height.is_finite() && line_height <= MAX_HEIGHT as f32 - PADDING * 2.0,
        "字体行高度量超出预览限制"
    );
    let mut masks = Masks::default();
    let mut placed = Vec::new();
    let mut missing_glyphs = 0;
    let mut missing_chinese = HashSet::new();
    let mut missing_english = HashSet::new();
    let mut missing_other = HashSet::new();
    let mut total_glyphs = 0;
    let mut line_count = 0;
    let mut min_y = 0.0_f32;
    let mut max_y = 0.0_f32;
    let available = WIDTH as f32 - 2.0 * PADDING;
    for paragraph in text.split('\n') {
        let clusters = shape_clusters(&face, paragraph, scale, size)?;
        let count: usize = clusters.iter().map(|c| c.glyphs.len()).sum();
        total_glyphs += count;
        ensure!(total_glyphs <= MAX_GLYPHS, "排版字形数量超过预览限制");
        if clusters
            .iter()
            .flat_map(|cluster| &cluster.glyphs)
            .any(|glyph| glyph.id == 0)
        {
            for run in script_runs(paragraph) {
                for ch in missing_source_chars(&face, run)? {
                    if is_chinese(ch) {
                        missing_chinese.insert(ch);
                    } else if is_latin_letter(ch) {
                        missing_english.insert(ch);
                    } else {
                        missing_other.insert(ch);
                    }
                }
            }
        }
        for glyph in clusters.iter().flat_map(|c| &c.glyphs) {
            masks.ensure(&face, glyph.id, size, scale)?;
            missing_glyphs += usize::from(glyph.id == 0);
        }
        for range in wrap(&clusters, &masks, available)? {
            let baseline = line_count as f32 * line_height + ascent;
            line_count += 1;
            ensure!(
                line_count as f32 * line_height + PADDING * 2.0 <= MAX_HEIGHT as f32,
                "文字排版超过 4096 px 高度，请减少文字或字号"
            );
            let (left, _) = line_extent(&clusters[range.clone()], &masks);
            let mut pen = PADDING - left.min(0.0);
            min_y = min_y.min(baseline - ascent);
            max_y = max_y.max(baseline - descent);
            for cluster in &clusters[range] {
                for glyph in &cluster.glyphs {
                    let mask = &masks.glyphs[&glyph.id];
                    let y = baseline + glyph.dy;
                    if mask.height != 0 {
                        min_y = min_y.min((y + mask.top as f32).floor());
                        max_y = max_y.max((y + mask.top as f32).ceil() + mask.height as f32);
                    }
                    placed.push(PlacedGlyph {
                        id: glyph.id,
                        x: pen + glyph.dx,
                        y,
                    });
                    pen += glyph.advance;
                }
            }
        }
    }
    max_y = max_y.max(line_count as f32 * line_height);
    let height = ((max_y - min_y).ceil() + PADDING * 2.0) as u32;
    ensure!(
        height <= MAX_HEIGHT,
        "字形轮廓超过预览高度限制，请减少文字或字号"
    );
    let len = WIDTH as usize * height as usize * 4;
    let background = if dark {
        [32, 28, 25, 255]
    } else {
        [250, 249, 247, 255]
    };
    let foreground = if dark { [235, 231, 229] } else { [40, 35, 30] };
    let warning = if dark { [97, 182, 255] } else { [38, 111, 194] };
    let mut bgra = Vec::new();
    bgra.try_reserve_exact(len)
        .context("无法分配预览图像内存")?;
    for _ in 0..len / 4 {
        bgra.extend_from_slice(&background);
    }
    for glyph in placed {
        let mask = &masks.glyphs[&glyph.id];
        let x = glyph.x.round() as i32 + mask.left;
        let y = (glyph.y + PADDING - min_y).round() as i32 + mask.top;
        blend(
            &mut bgra,
            WIDTH,
            height,
            mask,
            x,
            y,
            if glyph.id == 0 { warning } else { foreground },
        )?;
    }
    Ok(PreviewImage {
        width: WIDTH,
        height,
        bgra,
        missing_glyphs,
        coverage: GlyphCoverage {
            missing_chinese: chars_in_source_order(&text, &missing_chinese),
            missing_english: chars_in_source_order(&text, &missing_english),
            missing_other: chars_in_source_order(&text, &missing_other),
        },
    })
}

fn shape_clusters(
    face: &rustybuzz::Face<'_>,
    text: &str,
    scale: f32,
    size: f32,
) -> Result<Vec<Cluster>> {
    let mut result = Vec::new();
    let mut total_glyphs = 0;
    for run in script_runs(text) {
        let clusters = shape_run(face, run, scale, size)?;
        total_glyphs += clusters.iter().map(|c| c.glyphs.len()).sum::<usize>();
        ensure!(total_glyphs <= MAX_GLYPHS, "排版字形数量超过预览限制");
        result.extend(clusters);
    }
    Ok(result)
}

// HarfBuzz shapes a single script at a time. In a Chinese-first paragraph,
// a separate Latin run is needed to select the font's Latin GSUB/GPOS tables.
// Spaces, punctuation, digits and combining marks stay with their preceding run.
fn script_runs(text: &str) -> Vec<&str> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut current = None;
    for (index, ch) in text.char_indices() {
        let kind = if matches!(ch as u32, 0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af) {
            Some(0_u8)
        } else if ch.is_ascii_alphabetic()
            || (ch.is_alphabetic() && matches!(ch as u32, 0xc0..=0x24f | 0x1e00..=0x1eff))
        {
            Some(1)
        } else if matches!(ch as u32, 0x3040..=0x30ff | 0x31f0..=0x31ff) {
            Some(2)
        } else if matches!(ch as u32, 0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af) {
            Some(3)
        } else {
            None
        };
        if let Some(kind) = kind {
            if current.is_some_and(|previous| previous != kind) {
                runs.push(&text[start..index]);
                start = index;
            }
            current = Some(kind);
        }
    }
    if start < text.len() {
        runs.push(&text[start..]);
    }
    runs
}

fn shape_run(
    face: &rustybuzz::Face<'_>,
    text: &str,
    scale: f32,
    size: f32,
) -> Result<Vec<Cluster>> {
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    let shaped = rustybuzz::shape(face, &[], buffer);
    ensure!(shaped.len() <= MAX_GLYPHS, "排版字形数量超过预览限制");
    let mut clusters: Vec<Cluster> = Vec::new();
    let mut previous_cluster = None;
    for (info, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
        let cluster_index = info.cluster as usize;
        ensure!(
            text.is_char_boundary(cluster_index) && cluster_index <= text.len(),
            "字体排版返回无效字符位置"
        );
        if previous_cluster != Some(info.cluster) {
            let ch = text[cluster_index..].chars().next().unwrap_or(' ');
            clusters.push(Cluster {
                glyphs: Vec::new(),
                break_after: ch.is_whitespace()
                    || is_cjk(ch)
                    || matches!(ch, '-' | '、' | '。' | '，' | '！' | '？' | '；'),
                whitespace: ch.is_whitespace(),
                prohibit_start: "、。，．？！：；)]}）］｝〕〉》」』】〗〙〛’”".contains(ch),
                prohibit_end: "([{（［｛〔〈《「『【〖〘〚‘“".contains(ch),
            });
            previous_cluster = Some(info.cluster);
        }
        let id = u16::try_from(info.glyph_id).context("字体字形编号超出范围")?;
        let advance = if id == 0 {
            (position.x_advance as f32 * scale).max(size * 0.75)
        } else {
            position.x_advance as f32 * scale
        };
        let dx = position.x_offset as f32 * scale;
        let dy = -(position.y_offset as f32 * scale);
        ensure!(
            position.y_advance == 0
                && [advance, dx, dy]
                    .iter()
                    .all(|v| v.is_finite() && v.abs() <= size * 32.0),
            "字体排版度量异常或使用了不支持的纵向布局"
        );
        let cluster = clusters.last_mut().context("字体排版缺少字符簇")?;
        cluster.glyphs.push(Glyph {
            id,
            advance,
            dx,
            dy,
        });
    }
    Ok(clusters)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef | 0x20000..=0x323af)
}

fn is_chinese(c: char) -> bool {
    character_script(c) == rustybuzz::script::HAN
}

fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic() && character_script(c) == rustybuzz::script::LATIN
}

fn character_script(c: char) -> rustybuzz::Script {
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.add(c, 0);
    buffer.guess_segment_properties();
    buffer.script()
}

fn is_default_ignorable(c: char) -> bool {
    matches!(
        c as u32,
        0x00ad
            | 0x034f
            | 0x061c
            | 0x115f..=0x1160
            | 0x17b4..=0x17b5
            | 0x180b..=0x180f
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x206f
            | 0x3164
            | 0xfe00..=0xfe0f
            | 0xfeff
            | 0xffa0
            | 0xfff0..=0xfff8
            | 0x1bca0..=0x1bca3
            | 0x1d173..=0x1d17a
            | 0xe0000..=0xe0fff
    )
}

// Layout retains grapheme clusters; coverage uses character clusters so a missing
// mark does not label its successfully rendered base or composed neighbors.
fn missing_source_chars(face: &rustybuzz::Face<'_>, source: &str) -> Result<Vec<char>> {
    let shape = |features: &[rustybuzz::Feature], level| {
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(source);
        buffer.set_cluster_level(level);
        buffer.guess_segment_properties();
        rustybuzz::shape(face, features, buffer)
    };
    // Preserve source ranges for the real missing output, including a GSUB
    // ligature that itself becomes .notdef and consumes its input components.
    let actual = shape(&[], rustybuzz::BufferClusterLevel::Characters);
    let merged = shape(&[], rustybuzz::BufferClusterLevel::MonotoneCharacters);
    ensure!(
        actual.len() == merged.len()
            && actual
                .glyph_infos()
                .iter()
                .zip(merged.glyph_infos())
                .all(|(a, b)| a.glyph_id == b.glyph_id),
        "字体排版的字符映射不一致"
    );
    ensure!(actual.len() <= MAX_GLYPHS, "排版字形数量超过预览限制");
    let features = ["liga=0", "clig=0", "dlig=0", "hlig=0", "rlig=0"].map(|feature| {
        feature
            .parse::<rustybuzz::Feature>()
            .expect("valid feature")
    });
    let attributed = shape(&features, rustybuzz::BufferClusterLevel::Characters);
    ensure!(attributed.len() <= MAX_GLYPHS, "排版字形数量超过预览限制");

    let cluster_starts = |infos: &[rustybuzz::GlyphInfo]| -> Result<Vec<usize>> {
        let mut starts = Vec::with_capacity(infos.len() + 1);
        for info in infos {
            let start = info.cluster as usize;
            ensure!(
                source.is_char_boundary(start) && start <= source.len(),
                "字体排版返回无效字符位置"
            );
            starts.push(start);
        }
        starts.push(source.len());
        starts.sort_unstable();
        starts.dedup();
        Ok(starts)
    };
    let actual_starts = cluster_starts(actual.glyph_infos())?;
    let merged_starts = cluster_starts(merged.glyph_infos())?;
    let attributed_starts = cluster_starts(attributed.glyph_infos())?;
    let relevant = |start: usize, end: usize| {
        source[start..end]
            .chars()
            .filter(|ch| !ch.is_whitespace() && !ch.is_control() && !is_default_ignorable(*ch))
            .collect::<Vec<_>>()
    };
    let mut attributed_missing = HashSet::new();
    for info in attributed
        .glyph_infos()
        .iter()
        .filter(|info| info.glyph_id == 0)
    {
        let start = info.cluster as usize;
        attributed_missing.insert(start);
    }

    let mut missing = HashSet::new();
    for (index, info) in actual
        .glyph_infos()
        .iter()
        .enumerate()
        .filter(|(_, info)| info.glyph_id == 0)
    {
        let start = info.cluster as usize;
        if attributed_missing.contains(&start) {
            let end = attributed_starts[attributed_starts.partition_point(|&at| at <= start)];
            missing.extend(relevant(start, end));
            continue;
        }
        // A substitution-created .notdef owns the components consumed by its
        // merged cluster. Surviving mark clusters keep their own attribution.
        let merged_start = merged.glyph_infos()[index].cluster as usize;
        let merged_end = merged_starts[merged_starts.partition_point(|&at| at <= merged_start)];
        for &at in &attributed_starts {
            if at < merged_start
                || at >= merged_end
                || (at != start && actual_starts.binary_search(&at).is_ok())
            {
                continue;
            }
            let end = attributed_starts[attributed_starts.partition_point(|&next| next <= at)];
            missing.extend(relevant(at, end));
        }
    }
    Ok(chars_in_source_order(source, &missing))
}

fn chars_in_source_order(text: &str, missing: &HashSet<char>) -> Vec<char> {
    let mut seen = HashSet::new();
    text.chars()
        .filter(|ch| missing.contains(ch) && seen.insert(*ch))
        .collect()
}

#[derive(Clone, Copy, Default)]
struct LineExtent {
    pen: f32,
    left: f32,
    right: f32,
}

impl LineExtent {
    fn append(&mut self, cluster: &Cluster, masks: &Masks) {
        for glyph in &cluster.glyphs {
            let mask = &masks.glyphs[&glyph.id];
            if mask.width != 0 {
                let x = self.pen + glyph.dx + mask.left as f32;
                self.left = self.left.min(x.floor());
                self.right = self.right.max(x.ceil() + mask.width as f32);
            }
            self.pen += glyph.advance;
            self.right = self.right.max(self.pen);
        }
    }
}

fn line_extent(clusters: &[Cluster], masks: &Masks) -> (f32, f32) {
    let mut extent = LineExtent::default();
    for cluster in clusters {
        extent.append(cluster, masks);
    }
    (extent.left, extent.right)
}

fn wrap(clusters: &[Cluster], masks: &Masks, width: f32) -> Result<Vec<Range<usize>>> {
    if clusters.is_empty() {
        return Ok(std::iter::once(0..0).collect());
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < clusters.len() {
        let mut end = start;
        let mut last_break = None;
        let mut extent = LineExtent::default();
        while end < clusters.len() {
            let mut next = extent;
            next.append(&clusters[end], masks);
            if next.right - next.left > width {
                break;
            }
            extent = next;
            end += 1;
            if clusters[end - 1].break_after {
                last_break = Some(end);
            }
        }
        ensure!(end > start, "单个字符簇宽度超过预览画布，请降低字号");
        if end < clusters.len()
            && let Some(at) = last_break
        {
            end = at;
        }
        if end < clusters.len() {
            while end > start + 1
                && (clusters[end].prohibit_start || clusters[end - 1].prohibit_end)
            {
                end -= 1;
            }
        }
        ranges.push(start..end);
        start = end;
        // Discard only spaces at an automatic wrap, preserving explicit indentation.
        while start < clusters.len() && clusters[start].whitespace {
            start += 1;
        }
    }
    Ok(ranges)
}

fn missing_mask(size: f32) -> Mask {
    let width = (size * 0.6).ceil() as usize;
    let height = size.ceil() as usize;
    let border = (size / 24.0).ceil().max(1.0) as usize;
    let mut alpha = vec![0; width * height];
    for y in 0..height {
        for x in 0..width {
            if x < border || y < border || x + border >= width || y + border >= height {
                alpha[y * width + x] = 255;
            }
        }
    }
    Mask {
        left: 0,
        top: -(size * 0.8).ceil() as i32,
        width,
        height,
        alpha,
    }
}

fn rasterize(face: &rustybuzz::Face<'_>, id: u16, scale: f32) -> Result<Mask> {
    let glyph = GlyphId(id);
    ensure!(
        !face.is_color_glyph(glyph),
        "字形 {id} 使用彩色分层，暂不支持精确预览"
    );
    let Some(bounds) = face.glyph_bounding_box(glyph) else {
        ensure!(
            face.glyph_raster_image(glyph, u16::MAX).is_none()
                && face.glyph_svg_image(glyph).is_none(),
            "字形 {id} 只有位图或 SVG，暂不支持精确预览"
        );
        return Ok(Mask {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            alpha: Vec::new(),
        });
    };
    let left = (f32::from(bounds.x_min) * scale).floor() as i32;
    let top = (-f32::from(bounds.y_max) * scale).floor() as i32;
    let right = (f32::from(bounds.x_max) * scale).ceil() as i32;
    let bottom = (-f32::from(bounds.y_min) * scale).ceil() as i32;
    ensure!(right >= left && bottom >= top, "字形 {id} 的边界无效");
    let width = (right - left) as usize;
    let height = (bottom - top) as usize;
    ensure!(
        width <= MAX_MASK_SIDE && height <= MAX_MASK_SIDE && width * height <= MAX_MASK_PIXELS,
        "字形 {id} 的轮廓超过预览限制"
    );
    if width == 0 || height == 0 {
        return Ok(Mask {
            left,
            top,
            width: 0,
            height: 0,
            alpha: Vec::new(),
        });
    }
    let mut outline = RasterOutline {
        raster: Rasterizer::new(width, height),
        scale,
        left: left as f32,
        top: top as f32,
        current: point(0.0, 0.0),
        first: point(0.0, 0.0),
        segments: 0,
        invalid: false,
    };
    let outlined = face.outline_glyph(glyph, &mut outline);
    ensure!(!outline.invalid, "字形 {id} 的轮廓过于复杂或坐标异常");
    ensure!(
        outlined.is_some(),
        "无法读取字形 {id} 的轮廓（不替换为其他字体）"
    );
    let mut alpha = vec![0; width * height];
    outline.raster.for_each_pixel(|index, coverage| {
        alpha[index] = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
    });
    Ok(Mask {
        left,
        top,
        width,
        height,
        alpha,
    })
}

struct RasterOutline {
    raster: Rasterizer,
    scale: f32,
    left: f32,
    top: f32,
    current: Point,
    first: Point,
    segments: usize,
    invalid: bool,
}

impl RasterOutline {
    fn transform(&mut self, x: f32, y: f32) -> Point {
        let p = point(x * self.scale - self.left, -y * self.scale - self.top);
        self.segments += 1;
        if self.segments > MAX_OUTLINE_SEGMENTS
            || !p.x.is_finite()
            || !p.y.is_finite()
            || p.x.abs() > (MAX_MASK_SIDE * 4) as f32
            || p.y.abs() > (MAX_MASK_SIDE * 4) as f32
        {
            self.invalid = true;
        }
        p
    }
}

impl OutlineBuilder for RasterOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.transform(x, y);
        self.current = p;
        self.first = p;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.transform(x, y);
        if !self.invalid {
            self.raster.draw_line(self.current, p);
        }
        self.current = p;
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let p1 = self.transform(x1, y1);
        let p = self.transform(x, y);
        if !self.invalid {
            self.raster.draw_quad(self.current, p1, p);
        }
        self.current = p;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let p1 = self.transform(x1, y1);
        let p2 = self.transform(x2, y2);
        let p = self.transform(x, y);
        if !self.invalid {
            self.raster.draw_cubic(self.current, p1, p2, p);
        }
        self.current = p;
    }
    fn close(&mut self) {
        if !self.invalid {
            self.raster.draw_line(self.current, self.first);
        }
        self.current = self.first;
    }
}

fn blend(
    target: &mut [u8],
    width: u32,
    height: u32,
    mask: &Mask,
    x: i32,
    y: i32,
    color: [u8; 3],
) -> Result<()> {
    if mask.width == 0 || mask.height == 0 {
        return Ok(());
    }
    ensure!(
        x >= 0
            && y >= 0
            && x as usize + mask.width <= width as usize
            && y as usize + mask.height <= height as usize,
        "字形超出预览画布，请降低字号"
    );
    for row in 0..mask.height {
        for column in 0..mask.width {
            let a = u32::from(mask.alpha[row * mask.width + column]);
            if a == 0 {
                continue;
            }
            let pixel = ((y as usize + row) * width as usize + x as usize + column) * 4;
            for channel in 0..3 {
                target[pixel + channel] = ((u32::from(color[channel]) * a
                    + u32::from(target[pixel + channel]) * (255 - a)
                    + 127)
                    / 255) as u8;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::FontOrigin;
    use std::path::PathBuf;

    fn model(path: PathBuf, index: u32) -> FontFace {
        FontFace {
            id: String::new(),
            path,
            face_index: index,
            family: "Identical family name".into(),
            subfamily: String::new(),
            full_name: String::new(),
            postscript_name: String::new(),
            version: String::new(),
            manufacturer: String::new(),
            license_text: None,
            license_url: None,
            embedding_flags: None,
            sha256: String::new(),
            origin: FontOrigin::Folder,
            format: "ttf".into(),
            glyph_count: 0,
            is_variable: false,
        }
    }

    // System fonts are read-only fixtures. These tests never register, install or remove a font.
    fn system_font(name: &str) -> Option<PathBuf> {
        let root = std::env::var_os("WINDIR").map(PathBuf::from)?;
        let path = root.join("Fonts").join(name);
        path.is_file().then_some(path)
    }

    // A tiny, valid outline font with a deliberately restricted Unicode cmap.
    // Its bytes stay in memory; no system font or installed font is changed.
    fn coverage_font(supported: &[char]) -> Vec<u8> {
        coverage_font_with_tables(supported, Vec::new())
    }

    fn coverage_font_with_tables(
        supported: &[char],
        mut tables: Vec<([u8; 4], Vec<u8>)>,
    ) -> Vec<u8> {
        let mut head = vec![0; 54];
        head[..4].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5f0f_3cf5_u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[..4].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800_i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200_i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&2_u16.to_be_bytes());
        let mut maxp = vec![0; 32];
        maxp[..4].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&2_u16.to_be_bytes());
        let hmtx = [600_u16, 0, 600, 0]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        let mut glyf = [1_i16, 0, 0, 500, 700, 3, 0]
            .into_iter()
            .flat_map(i16::to_be_bytes)
            .collect::<Vec<_>>();
        glyf.extend_from_slice(&[1, 1, 1, 1]);
        for value in [0_i16, 500, 0, -500, 0, 0, 700, 0] {
            glyf.extend_from_slice(&value.to_be_bytes());
        }
        let loca = [0_u16, 0, (glyf.len() / 2) as u16]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        let mut chars = supported.to_vec();
        chars.sort_unstable();
        chars.dedup();
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 10, 0, 0, 0, 12, 0, 12, 0, 0];
        cmap.extend_from_slice(&(16_u32 + chars.len() as u32 * 12).to_be_bytes());
        cmap.extend_from_slice(&0_u32.to_be_bytes());
        cmap.extend_from_slice(&(chars.len() as u32).to_be_bytes());
        for ch in chars {
            cmap.extend_from_slice(&(ch as u32).to_be_bytes());
            cmap.extend_from_slice(&(ch as u32).to_be_bytes());
            cmap.extend_from_slice(&1_u32.to_be_bytes());
        }
        tables.extend([
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", maxp),
            (*b"hmtx", hmtx),
            (*b"glyf", glyf),
            (*b"loca", loca),
            (*b"cmap", cmap),
        ]);
        tables.sort_by_key(|(tag, _)| *tag);
        let mut bytes = vec![0; 12 + tables.len() * 16];
        bytes[..4].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
        bytes[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
        for (index, (tag, data)) in tables.into_iter().enumerate() {
            while !bytes.len().is_multiple_of(4) {
                bytes.push(0);
            }
            let at = 12 + index * 16;
            let offset = bytes.len() as u32;
            bytes[at..at + 4].copy_from_slice(&tag);
            bytes[at + 8..at + 12].copy_from_slice(&offset.to_be_bytes());
            bytes[at + 12..at + 16].copy_from_slice(&(data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&data);
        }
        bytes
    }

    // GSUB combines two supported glyphs, ignoring a missing combining mark.
    // GDEF marks glyph 0 as a mark so this tests an actual skipped-mark ligature.
    fn ligature_coverage_font(ligature: u16) -> Vec<u8> {
        let mut gsub = vec![0, 1, 0, 0, 0, 10, 0, 30, 0, 44];
        gsub.extend_from_slice(&[
            0, 1, b'D', b'F', b'L', b'T', 0, 8, 0, 4, 0, 0, 0, 0, 255, 255, 0, 1, 0, 0,
        ]);
        gsub.extend_from_slice(&[0, 1, b'l', b'i', b'g', b'a', 0, 8, 0, 0, 0, 1, 0, 0]);
        for value in [
            1_u16, 4, 4, 8, 1, 8, 1, 18, 1, 8, 1, 4, ligature, 2, 1, 1, 1, 1,
        ] {
            gsub.extend_from_slice(&value.to_be_bytes());
        }
        let gdef = [1_u16, 0, 12, 0, 0, 0, 1, 0, 2, 3, 1]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect();
        coverage_font_with_tables(
            &['A', 'f', 'i', ' '],
            vec![(*b"GSUB", gsub), (*b"GDEF", gdef)],
        )
    }

    #[test]
    fn public_preview_keeps_supported_ligature_letters_out_of_missing_marks() {
        let bytes = ligature_coverage_font(1);
        let ligature = render_bytes(&bytes, 0, "fi", 32.0, false).unwrap();
        let single = render_bytes(&bytes, 0, "A", 32.0, false).unwrap();
        assert_eq!(
            ligature.bgra, single.bgra,
            "GSUB must actually combine f and i"
        );
        assert!(ligature.coverage.is_complete());
        let marked = render_bytes(&bytes, 0, "f\u{301}i", 32.0, false).unwrap();
        assert_eq!(marked.missing_glyphs, 1);
        assert!(marked.coverage.missing_english.is_empty());
        assert_eq!(marked.coverage.missing_other, vec!['\u{301}']);
    }

    #[test]
    fn public_preview_reports_every_original_character_of_a_missing_ligature() {
        let bytes = ligature_coverage_font(0);
        let image = render_bytes(&bytes, 0, "fi", 32.0, false).unwrap();
        assert_eq!(image.missing_glyphs, 1);
        assert_eq!(image.coverage.missing_english, vec!['f', 'i']);
        assert!(image.coverage.missing_other.is_empty());
        let marked = render_bytes(&bytes, 0, "f\u{301}i", 32.0, false).unwrap();
        assert_eq!(marked.missing_glyphs, 2);
        assert_eq!(marked.coverage.missing_english, vec!['f', 'i']);
        assert_eq!(marked.coverage.missing_other, vec!['\u{301}']);
    }

    #[test]
    fn public_preview_reports_unique_missing_characters_by_actual_script() {
        let bytes = coverage_font(&['A', ' ']);
        let image = render_bytes(&bytes, 0, "A中文QΩ中Q", 32.0, false).unwrap();
        assert_eq!(image.missing_glyphs, 6);
        assert_eq!(image.coverage.missing_chinese, vec!['中', '文']);
        assert_eq!(image.coverage.missing_english, vec!['Q']);
        assert_eq!(image.coverage.missing_other, vec!['Ω']);
        assert!(!image.coverage.is_complete());
    }

    #[test]
    fn public_preview_does_not_misattribute_combining_marks_or_report_spacing() {
        let bytes = coverage_font(&['A']);
        let combining = render_bytes(&bytes, 0, "A\u{301}", 32.0, false).unwrap();
        assert!(combining.coverage.missing_chinese.is_empty());
        assert!(combining.coverage.missing_english.is_empty());
        assert_eq!(combining.coverage.missing_other, vec!['\u{301}']);

        let spacing = render_bytes(&bytes, 0, " A \t", 32.0, false).unwrap();
        assert!(spacing.coverage.is_complete());
        assert!(
            spacing.missing_glyphs > 0,
            "legacy .notdef count is retained"
        );
    }

    #[test]
    fn public_preview_only_reports_unrendered_mark_when_composed_base_is_present() {
        let bytes = coverage_font(&['A', 'Á', ' ']);
        let image = render_bytes(&bytes, 0, "A\u{301}\u{351}", 32.0, false).unwrap();
        assert_eq!(image.missing_glyphs, 1);
        assert!(image.coverage.missing_chinese.is_empty());
        assert!(image.coverage.missing_english.is_empty());
        assert_eq!(image.coverage.missing_other, vec!['\u{351}']);
    }

    #[test]
    fn public_preview_only_reports_missing_mark_after_unicode_reordering() {
        let bytes = coverage_font(&['A', '\u{315}', ' ']);
        let image = render_bytes(&bytes, 0, "A\u{315}\u{300}", 32.0, false).unwrap();
        assert_eq!(image.missing_glyphs, 1);
        assert!(image.coverage.missing_chinese.is_empty());
        assert!(image.coverage.missing_english.is_empty());
        assert_eq!(image.coverage.missing_other, vec!['\u{300}']);
    }

    #[test]
    fn public_preview_classifies_extended_han_and_latin_as_original_characters() {
        let bytes = coverage_font(&['A', ' ']);
        let image = render_bytes(&bytes, 0, "〇𠀀éɐⱥꞨꭓＡΩ9!", 32.0, false).unwrap();
        assert_eq!(image.coverage.missing_chinese, vec!['〇', '𠀀']);
        assert_eq!(
            image.coverage.missing_english,
            vec!['é', 'ɐ', 'ⱥ', 'Ꞩ', 'ꭓ', 'Ａ']
        );
        assert_eq!(image.coverage.missing_other, vec!['Ω', '9', '!']);
    }

    #[test]
    fn rejects_unbounded_or_invalid_input_before_opening_file() {
        let face = model(PathBuf::from("nonexistent-preview-font"), 0);
        for size in [f32::NAN, f32::INFINITY, 0.0, 161.0] {
            assert!(
                render_preview(&face, "A", size, false)
                    .unwrap_err()
                    .to_string()
                    .contains("字号")
            );
        }
        assert!(
            render_preview(&face, &"a".repeat(4097), 32.0, false)
                .unwrap_err()
                .to_string()
                .contains("4096")
        );
        assert!(
            render_preview(&face, "a\0b", 32.0, false)
                .unwrap_err()
                .to_string()
                .contains("控制字符")
        );
        assert!(
            render_preview(&face, &"\t".repeat(1025), 32.0, false)
                .unwrap_err()
                .to_string()
                .contains("制表符")
        );
    }

    #[test]
    fn invalid_font_and_collection_index_never_fall_back() {
        assert!(render_bytes(b"not a font", 0, "A", 32.0, false).is_err());
        let Some(path) = system_font("arial.ttf") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        assert!(render_bytes(&bytes, u32::MAX, "A", 32.0, false).is_err());
    }

    #[test]
    fn produces_opaque_bgra_and_visible_missing_glyphs() {
        let Some(path) = system_font("arial.ttf") else {
            return;
        };
        let face = model(path, 0);
        let image = render_preview(&face, "AV office \u{10ffff}\u{10ffff}", 48.0, false).unwrap();
        assert_eq!(image.width, WIDTH);
        assert_eq!(
            image.bgra.len(),
            image.width as usize * image.height as usize * 4
        );
        assert_eq!(image.missing_glyphs, 2);
        assert_eq!(&image.bgra[..4], &[250, 249, 247, 255]);
        assert!(image.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(
            image
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[..3] == [38, 111, 194])
        );
        assert!(
            image
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[..3] == [40, 35, 30])
        );
        let dark = render_preview(&face, "AV office", 48.0, true).unwrap();
        assert_eq!(&dark.bgra[..4], &[32, 28, 25, 255]);
    }

    #[test]
    fn uses_file_bytes_even_when_family_names_are_identical() {
        let (Some(arial), Some(times)) = (system_font("arial.ttf"), system_font("times.ttf"))
        else {
            return;
        };
        let a = render_preview(&model(arial, 0), "AV office 0123", 48.0, false).unwrap();
        let b = render_preview(&model(times, 0), "AV office 0123", 48.0, false).unwrap();
        assert_ne!((a.height, a.bgra), (b.height, b.bgra));
    }

    #[test]
    fn rejects_file_changed_since_scan() {
        let Some(path) = system_font("arial.ttf") else {
            return;
        };
        let mut face = model(path, 0);
        face.sha256 = "00".repeat(32);
        assert!(
            render_preview(&face, "A", 32.0, false)
                .unwrap_err()
                .to_string()
                .contains("已变化")
        );
        face.sha256 = format!("{:x}", Sha256::digest(std::fs::read(&face.path).unwrap()));
        assert!(render_preview(&face, "A", 32.0, false).is_ok());
    }

    #[test]
    fn preserves_ligatures_and_wraps_without_splitting_clusters() {
        let Some(path) = system_font("arial.ttf") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let face = rustybuzz::Face::from_slice(&bytes, 0).unwrap();
        let clusters = shape_clusters(
            &face,
            "AV a\u{301} office",
            48.0 / face.units_per_em() as f32,
            48.0,
        )
        .unwrap();
        assert!(
            clusters.iter().map(|c| c.glyphs.len()).sum::<usize>()
                <= "AV a\u{301} office".chars().count()
        );
        let short = render_bytes(&bytes, 0, "Font preview", 48.0, false).unwrap();
        let long = render_bytes(
            &bytes,
            0,
            &"Font preview with wrapping. ".repeat(25),
            48.0,
            false,
        )
        .unwrap();
        assert!(long.height > short.height);
        assert!(render_bytes(&bytes, 0, &"A\n".repeat(200), 48.0, false).is_err());
    }

    // Build a collection from two real, read-only fonts in memory, rebasing table
    // offsets. Equality with the standalone second font proves index 1 selection.
    fn collection(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut result = b"ttcf\0\x01\0\0".to_vec();
        result.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
        result.resize(12 + fonts.len() * 4, 0);
        for (index, font) in fonts.iter().enumerate() {
            while !result.len().is_multiple_of(4) {
                result.push(0);
            }
            let base = result.len();
            result[12 + index * 4..16 + index * 4].copy_from_slice(&(base as u32).to_be_bytes());
            result.extend_from_slice(font);
            let tables = u16::from_be_bytes(font[4..6].try_into().unwrap()) as usize;
            for table in 0..tables {
                let at = 12 + table * 16 + 8;
                let offset = u32::from_be_bytes(font[at..at + 4].try_into().unwrap());
                result[base + at..base + at + 4]
                    .copy_from_slice(&(offset + base as u32).to_be_bytes());
            }
        }
        result
    }

    #[test]
    fn collection_nonzero_face_is_pixel_exact() {
        let (Some(arial), Some(times)) = (system_font("arial.ttf"), system_font("times.ttf"))
        else {
            return;
        };
        let a = std::fs::read(arial).unwrap();
        let b = std::fs::read(times).unwrap();
        let expected = render_bytes(&b, 0, "AV office 0123", 40.0, false).unwrap();
        let ttc = collection(&[a, b]);
        let actual = render_bytes(&ttc, 1, "AV office 0123", 40.0, false).unwrap();
        assert_eq!(actual.height, expected.height);
        assert_eq!(actual.bgra, expected.bgra);
        assert_eq!(actual.missing_glyphs, expected.missing_glyphs);
        assert!(render_bytes(&ttc, 2, "A", 40.0, false).is_err());
    }

    #[test]
    fn mixed_chinese_keeps_latin_gsub_gpos_and_actual_pixel_size() {
        let Some(path) = system_font("Noto Sans CJK SC Regular.otf") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let face = rustybuzz::Face::from_slice(&bytes, 0).unwrap();
        assert!(face.tables().gpos.is_some());
        let scale = 40.0 / face.units_per_em() as f32;
        let mixed = shape_clusters(&face, "中文AVTooffice ffi中", scale, 40.0).unwrap();
        let leading = shape_run(&face, "中文", scale, 40.0).unwrap();
        let latin = shape_run(&face, "AVTooffice ffi", scale, 40.0).unwrap();
        let signature = |clusters: &[Cluster]| {
            clusters
                .iter()
                .flat_map(|c| &c.glyphs)
                .map(|g| (g.id, g.advance.to_bits(), g.dx.to_bits(), g.dy.to_bits()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            signature(&mixed[leading.len()..leading.len() + latin.len()]),
            signature(&latin)
        );
        let mut kerned = rustybuzz::UnicodeBuffer::new();
        kerned.push_str("AVTo");
        kerned.guess_segment_properties();
        let mut unkerned = rustybuzz::UnicodeBuffer::new();
        unkerned.push_str("AVTo");
        unkerned.guess_segment_properties();
        let on = rustybuzz::shape(&face, &[], kerned);
        let off = rustybuzz::shape(&face, &["kern=0".parse().unwrap()], unkerned);
        let width = |s: &rustybuzz::GlyphBuffer| {
            s.glyph_positions()
                .iter()
                .map(|p| p.x_advance as i64)
                .sum::<i64>()
        };
        assert_ne!(
            width(&on),
            width(&off),
            "GPOS kerning must affect this real font"
        );
        let glyph = face.glyph_index('A').unwrap().0;
        let small = rasterize(&face, glyph, 32.0 / face.units_per_em() as f32).unwrap();
        let large = rasterize(&face, glyph, 64.0 / face.units_per_em() as f32).unwrap();
        assert!((large.width as i32 - small.width as i32 * 2).abs() <= 2);
        assert!((large.height as i32 - small.height as i32 * 2).abs() <= 2);
    }

    #[test]
    fn chinese_wrap_keeps_common_punctuation_with_its_neighbor() {
        let Some(path) = system_font("msyh.ttc") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let face = rustybuzz::Face::from_slice(&bytes, 1).unwrap();
        let size = 40.0;
        let scale = size / face.units_per_em() as f32;
        let clusters = shape_clusters(&face, "中文，预览（字体）测试。", scale, size).unwrap();
        let mut masks = Masks::default();
        for glyph in clusters.iter().flat_map(|c| &c.glyphs) {
            masks.ensure(&face, glyph.id, size, scale).unwrap();
        }
        for range in wrap(&clusters, &masks, 100.0).unwrap() {
            assert!(!clusters[range.start].prohibit_start);
            assert!(!clusters[range.end - 1].prohibit_end);
        }
    }

    #[test]
    fn maximum_length_including_zero_advance_glyphs_is_bounded() {
        let Some(path) = system_font("msyh.ttc") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for text in [
            "A".repeat(MAX_TEXT_CHARS),
            "中A".repeat(MAX_TEXT_CHARS / 2),
            "\u{200b}".repeat(MAX_TEXT_CHARS),
        ] {
            let start = std::time::Instant::now();
            let image = render_bytes(&bytes, 1, &text, 8.0, false).unwrap();
            assert_eq!(image.width, WIDTH);
            assert!(image.height <= MAX_HEIGHT);
            assert_eq!(
                image.bgra.len(),
                image.width as usize * image.height as usize * 4
            );
            eprintln!(
                "4096-char preview ({:?}): {:?}",
                text.chars().next().unwrap(),
                start.elapsed()
            );
        }
    }

    #[test]
    fn color_layer_glyph_is_an_explicit_error() {
        let Some(path) = system_font("seguiemj.ttf") else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        let font = rustybuzz::Face::from_slice(&bytes, 0).unwrap();
        let Some(glyph) = font.glyph_index('😀') else {
            return;
        };
        if font.is_color_glyph(glyph) {
            assert!(
                render_preview(&model(path, 0), "😀", 40.0, false)
                    .unwrap_err()
                    .to_string()
                    .contains("彩色分层")
            );
        }
    }

    #[test]
    fn cff_and_cff2_default_outlines_are_supported() {
        for (name, variable) in [
            ("Noto Sans CJK SC Regular.otf", false),
            ("SourceHanSansSC-VF.otf", true),
        ] {
            let Some(path) = system_font(name) else {
                continue;
            };
            let bytes = std::fs::read(&path).unwrap();
            let font = rustybuzz::Face::from_slice(&bytes, 0).unwrap();
            assert!(font.tables().cff.is_some() || font.tables().cff2.is_some());
            assert_eq!(font.is_variable(), variable);
            let image = render_preview(
                &model(path, 0),
                "字集 FontManager AV 123 中文预览",
                40.0,
                false,
            )
            .unwrap();
            assert_eq!(image.missing_glyphs, 0);
            assert!(
                image
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[..3] == [40, 35, 30])
            );
        }
    }

    #[test]
    fn chinese_collection_and_variable_default_instance_are_supported() {
        if let Some(path) = system_font("msyh.ttc") {
            let image = render_preview(
                &model(path, 1),
                "字集：中英文 FontManager，预览。",
                44.0,
                false,
            )
            .unwrap();
            assert_eq!(image.missing_glyphs, 0);
        }
        if let Some(path) = system_font("bahnschrift.ttf") {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                rustybuzz::Face::from_slice(&bytes, 0)
                    .unwrap()
                    .is_variable()
            );
            let image =
                render_preview(&model(path, 0), "Variable default AV 123", 44.0, false).unwrap();
            assert_eq!(image.missing_glyphs, 0);
            assert!(
                image
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[..3] == [40, 35, 30])
            );
        }
    }
}
