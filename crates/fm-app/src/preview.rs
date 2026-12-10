//! Exact-file font preview engine with pluggable DirectWrite (ClearType + Color Fonts +
//! Variable Axes) and pure-Rust software backends, plus zero-fallback GlyphCoverage detection.

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use anyhow::{Context, Result, ensure};
use fm_core::FontFace;
use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder, Tag};
use std::{fs, path::Path};

const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
const PADDING: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderBackend {
    DirectWrite,
    Software,
}

#[derive(Clone, Debug)]
pub struct VariationAxisInfo {
    pub tag: [u8; 4],
    pub label: String,
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

pub fn inspect_variation_axes(path: &Path, face_index: u32) -> Vec<VariationAxisInfo> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(face) = rustybuzz::ttf_parser::Face::parse(&bytes, face_index) else {
        return Vec::new();
    };
    if !face.is_variable() {
        return Vec::new();
    }
    face.variation_axes()
        .into_iter()
        .filter(|a| !a.hidden && a.max_value > a.min_value)
        .map(|a| {
            let tag = a.tag.to_bytes();
            let tag_str = std::str::from_utf8(&tag).unwrap_or("axis");
            let label = match tag_str {
                "wght" => "字重 (wght)".to_string(),
                "wdth" => "字宽 (wdth)".to_string(),
                "opsz" => "视觉尺寸 (opsz)".to_string(),
                "slnt" => "倾斜 (slnt)".to_string(),
                "ital" => "斜体 (ital)".to_string(),
                other => other.to_string(),
            };
            VariationAxisInfo {
                tag,
                label,
                min: a.min_value,
                default: a.def_value,
                max: a.max_value,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct GlyphCoverage {
    pub missing_cjk: Vec<char>,
    pub missing_latin: Vec<char>,
    pub missing_other: Vec<char>,
}

impl GlyphCoverage {
    pub fn is_complete(&self) -> bool {
        self.missing_cjk.is_empty()
            && self.missing_latin.is_empty()
            && self.missing_other.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.is_complete() {
            return "当前试字全部支持 ✓".into();
        }
        let mut parts = Vec::new();
        if !self.missing_cjk.is_empty() {
            parts.push(format!("缺汉字 {} 个", self.missing_cjk.len()));
        }
        if !self.missing_latin.is_empty() {
            parts.push(format!("缺英文 {} 个", self.missing_latin.len()));
        }
        if !self.missing_other.is_empty() {
            parts.push(format!("缺其他 {} 个", self.missing_other.len()));
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug)]
pub struct PreviewBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub coverage: GlyphCoverage,
}

struct OutlineAdapter<'a> {
    rasterizer: &'a mut Rasterizer,
    scale: f32,
    ox: f32,
    oy: f32,
    start: Point,
    cur: Point,
}

impl<'a> OutlineAdapter<'a> {
    fn map(&self, x: f32, y: f32) -> Point {
        point(x * self.scale + self.ox, -y * self.scale + self.oy)
    }
}

impl OutlineBuilder for OutlineAdapter<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.start = p;
        self.cur = p;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.rasterizer.draw_line(self.cur, p);
        self.cur = p;
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let c = self.map(x1, y1);
        let p = self.map(x, y);
        self.rasterizer.draw_quad(self.cur, c, p);
        self.cur = p;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let c1 = self.map(x1, y1);
        let c2 = self.map(x2, y2);
        let p = self.map(x, y);
        self.rasterizer.draw_cubic(self.cur, c1, c2, p);
        self.cur = p;
    }
    fn close(&mut self) {
        if self.cur != self.start {
            self.rasterizer.draw_line(self.cur, self.start);
            self.cur = self.start;
        }
    }
}

/// Fast single-line thumbnail renderer for list cards (420px wide, 22px font size).
pub fn render_thumbnail(
    face: &FontFace,
    text: &str,
    dark: bool,
    backend: RenderBackend,
) -> Result<PreviewBitmap> {
    let first_line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("字里行间，皆有风景 Abc 0123");
    let snippet: String = first_line.chars().take(28).collect();
    render_face_preview(face, &snippet, 22.0, 420, dark, backend, &[])
}

pub fn render_face_preview(
    face: &FontFace,
    text: &str,
    font_size: f32,
    max_width: u32,
    dark: bool,
    backend: RenderBackend,
    variations: &[([u8; 4], f32)],
) -> Result<PreviewBitmap> {
    let meta = fs::metadata(&face.path).context("读取字体文件失败")?;
    ensure!(meta.len() <= MAX_FONT_BYTES, "字体超过 128 MiB 预览限制");
    let bytes = fs::read(&face.path)?;
    let mut rb_face =
        rustybuzz::Face::from_slice(&bytes, face.face_index).context("解析字体轮廓失败")?;
    if !variations.is_empty() {
        let rb_vars: Vec<rustybuzz::Variation> = variations
            .iter()
            .map(|(tag, val)| rustybuzz::Variation {
                tag: Tag::from_bytes(tag),
                value: *val,
            })
            .collect();
        rb_face.set_variations(&rb_vars);
    }

    let lines: Vec<&str> = if text.trim().is_empty() {
        vec!["字里行间，皆有风景。Abc 0123"]
    } else {
        text.lines().take(6).collect()
    };

    // Always compute exact zero-fallback glyph coverage via rustybuzz shaping
    let coverage = measure_coverage(&rb_face, &lines);

    #[cfg(windows)]
    if backend == RenderBackend::DirectWrite
        && let Ok(dw) = crate::dwrite::render_directwrite(
            &face.path,
            &face.family,
            &lines.join("\n"),
            font_size,
            max_width,
            dark,
            variations,
        )
    {
        return Ok(PreviewBitmap {
            width: dw.width,
            height: dw.height,
            rgba: dw.rgba,
            coverage,
        });
    }

    render_software(&rb_face, &lines, font_size, max_width, dark, coverage)
}

fn measure_coverage(rb_face: &rustybuzz::Face<'_>, lines: &[&str]) -> GlyphCoverage {
    let mut coverage = GlyphCoverage::default();
    let mut seen_missing = std::collections::HashSet::new();
    for line in lines {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(line);
        let shaped = rustybuzz::shape(rb_face, &[], buf);
        for info in shaped.glyph_infos() {
            if info.glyph_id == 0
                && let Some(ch) = line
                    .get(info.cluster as usize..)
                    .and_then(|s| s.chars().next())
                && !ch.is_whitespace()
                && seen_missing.insert(ch)
            {
                if ('\u{4E00}'..='\u{9FFF}').contains(&ch)
                    || ('\u{3400}'..='\u{4DBF}').contains(&ch)
                {
                    coverage.missing_cjk.push(ch);
                } else if ch.is_ascii_alphabetic() {
                    coverage.missing_latin.push(ch);
                } else {
                    coverage.missing_other.push(ch);
                }
            }
        }
    }
    coverage
}

fn render_software(
    rb_face: &rustybuzz::Face<'_>,
    lines: &[&str],
    font_size: f32,
    max_width: u32,
    dark: bool,
    coverage: GlyphCoverage,
) -> Result<PreviewBitmap> {
    let upem = rb_face.units_per_em().max(1) as f32;
    let scale = font_size / upem;
    let ascender = (rb_face.ascender() as f32 * scale).max(font_size * 0.8);
    let descender = (rb_face.descender() as f32 * scale).min(-font_size * 0.2);
    let line_height = (ascender - descender + font_size * 0.35).ceil();

    let width = max_width.clamp(320, 1200);
    let height = ((lines.len() as f32 * line_height + PADDING * 2.0).ceil() as u32).clamp(64, 900);

    let (bg, fg) = if dark {
        ([28u8, 31, 38, 255], [240u8, 242, 246])
    } else {
        ([255u8, 255, 255, 255], [28u8, 32, 46])
    };
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for px in rgba.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }

    for (line_idx, line) in lines.iter().enumerate() {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(line);
        let shaped = rustybuzz::shape(rb_face, &[], buf);
        let infos = shaped.glyph_infos();
        let positions = shaped.glyph_positions();

        let mut pen_x = PADDING;
        let baseline_y = PADDING + ascender + line_idx as f32 * line_height;

        for (info, pos) in infos.iter().zip(positions.iter()) {
            let gid = GlyphId(info.glyph_id as u16);
            if let Some(bbox) = rb_face.glyph_bounding_box(gid) {
                let gx = pen_x + pos.x_offset as f32 * scale;
                let gy = baseline_y - pos.y_offset as f32 * scale;
                let min_x = (bbox.x_min as f32 * scale + gx).floor() as i32;
                let max_x = (bbox.x_max as f32 * scale + gx).ceil() as i32;
                let min_y = (-bbox.y_max as f32 * scale + gy).floor() as i32;
                let max_y = (-bbox.y_min as f32 * scale + gy).ceil() as i32;
                let gw = (max_x - min_x).max(0) as usize;
                let gh = (max_y - min_y).max(0) as usize;

                if gw > 0 && gh > 0 && gw <= 512 && gh <= 512 {
                    let mut rasterizer = Rasterizer::new(gw, gh);
                    let mut adapter = OutlineAdapter {
                        rasterizer: &mut rasterizer,
                        scale,
                        ox: gx - min_x as f32,
                        oy: gy - min_y as f32,
                        start: point(0.0, 0.0),
                        cur: point(0.0, 0.0),
                    };
                    rb_face.outline_glyph(gid, &mut adapter);
                    rasterizer.for_each_pixel_2d(|rx, ry, alpha| {
                        let tx = min_x + rx as i32;
                        let ty = min_y + ry as i32;
                        if tx >= 0 && ty >= 0 && (tx as u32) < width && (ty as u32) < height {
                            let a = alpha.clamp(0.0, 1.0);
                            if a > 0.001 {
                                let idx = ((ty as u32 * width + tx as u32) * 4) as usize;
                                for c in 0..3 {
                                    let dst = rgba[idx + c] as f32;
                                    rgba[idx + c] =
                                        (fg[c] as f32 * a + dst * (1.0 - a)).round() as u8;
                                }
                            }
                        }
                    });
                }
            }

            pen_x += pos.x_advance as f32 * scale;
            if pen_x > width as f32 - PADDING {
                break;
            }
        }
    }

    Ok(PreviewBitmap {
        width,
        height,
        rgba,
        coverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_core::FontOrigin;

    #[test]
    fn directwrite_renders_windows_system_font_with_nonzero_pixels() {
        let candidate = std::path::Path::new(r"C:\Windows\Fonts\segoeui.ttf");
        if !candidate.is_file() {
            return;
        }
        let face = FontFace {
            id: "test".into(),
            path: candidate.to_path_buf(),
            face_index: 0,
            family: "Segoe UI".into(),
            subfamily: "Regular".into(),
            full_name: "Segoe UI".into(),
            version: String::new(),
            manufacturer: String::new(),
            copyright: String::new(),
            license_text: String::new(),
            license_url: String::new(),
            sha256: String::new(),
            origin: FontOrigin::SystemInstalled,
            format: "TTF".into(),
            glyph_count: 1000,
            is_variable: false,
            activated: false,
        };
        let bmp = render_face_preview(
            &face,
            "Hello DirectWrite 123",
            36.0,
            480,
            false,
            RenderBackend::DirectWrite,
            &[],
        )
        .expect("DirectWrite render should succeed");
        assert!(bmp.width == 480 && bmp.height >= 64);
        assert!(bmp.coverage.is_complete());
        // Verify actual ink was drawn (not pure white background)
        let non_white = bmp
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
            .count();
        assert!(
            non_white > 100,
            "expected drawn glyphs, got {non_white} ink pixels"
        );
    }

    #[test]
    fn directwrite_variable_axes_change_rendered_pixels() {
        let candidate = std::path::Path::new(r"C:\Windows\Fonts\bahnschrift.ttf");
        if !candidate.is_file() {
            return;
        }
        let axes = inspect_variation_axes(candidate, 0);
        assert!(
            axes.iter().any(|a| &a.tag == b"wght"),
            "bahnschrift.ttf should expose wght axis"
        );
        let face = FontFace {
            id: "var".into(),
            path: candidate.to_path_buf(),
            face_index: 0,
            family: "Bahnschrift".into(),
            subfamily: "Regular".into(),
            full_name: "Bahnschrift".into(),
            version: String::new(),
            manufacturer: String::new(),
            copyright: String::new(),
            license_text: String::new(),
            license_url: String::new(),
            sha256: String::new(),
            origin: FontOrigin::SystemInstalled,
            format: "TTF".into(),
            glyph_count: 1000,
            is_variable: true,
            activated: false,
        };
        let thin = render_face_preview(
            &face,
            "Variable Axis 2026",
            42.0,
            480,
            false,
            RenderBackend::DirectWrite,
            &[(*b"wght", 300.0)],
        )
        .unwrap();
        let bold = render_face_preview(
            &face,
            "Variable Axis 2026",
            42.0,
            480,
            false,
            RenderBackend::DirectWrite,
            &[(*b"wght", 700.0)],
        )
        .unwrap();
        assert_ne!(
            thin.rgba, bold.rgba,
            "wght=300 and wght=700 must produce distinct rendered pixels"
        );
    }

    #[test]
    fn directwrite_renders_color_emoji_with_chromatic_pixels() {
        let candidate = std::path::Path::new(r"C:\Windows\Fonts\seguiemj.ttf");
        if !candidate.is_file() {
            return;
        }
        let face = FontFace {
            id: "emoji".into(),
            path: candidate.to_path_buf(),
            face_index: 0,
            family: "Segoe UI Emoji".into(),
            subfamily: "Regular".into(),
            full_name: "Segoe UI Emoji".into(),
            version: String::new(),
            manufacturer: String::new(),
            copyright: String::new(),
            license_text: String::new(),
            license_url: String::new(),
            sha256: String::new(),
            origin: FontOrigin::SystemInstalled,
            format: "TTF".into(),
            glyph_count: 1000,
            is_variable: false,
            activated: false,
        };
        let bmp = render_face_preview(
            &face,
            "🎨🔥🚀",
            48.0,
            400,
            false,
            RenderBackend::DirectWrite,
            &[],
        )
        .unwrap();
        let colorful_pixels = bmp
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| {
                let max_c = px[0].max(px[1]).max(px[2]);
                let min_c = px[0].min(px[1]).min(px[2]);
                max_c.saturating_sub(min_c) >= 30
            })
            .count();
        assert!(
            colorful_pixels > 50,
            "expected multi-color COLR emoji pixels, got {colorful_pixels}"
        );
    }
}
