//! Exact-file font preview engine with pluggable DirectWrite (ClearType + Color Fonts +
//! Variable Axes) and pure-Rust software backends, plus zero-fallback GlyphCoverage detection.

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use anyhow::{Context, Result, ensure};
use fm_core::{FontFace, Instance, Library, project::Typeset, scan};
use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder, Tag};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

const PADDING: f32 = 16.0;

#[derive(Clone, Debug)]
pub struct Spec {
    pub item: Instance,
    pub layout: Typeset,
    pub width: u32,
    pub height: u32,
    pub dark: bool,
}
pub fn color(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}
impl Spec {
    pub fn colors(&self) -> ([u8; 3], [u8; 3]) {
        let (bg, fg) = if self.dark {
            ([29, 33, 38], [239, 242, 245])
        } else {
            ([255; 3], [28, 32, 46])
        };
        (
            color(&self.layout.paper).unwrap_or(bg),
            color(&self.layout.ink).unwrap_or(fg),
        )
    }
}
#[derive(Debug)]
pub struct Run<'a> {
    pub face: &'a FontFace,
    pub text: &'a str,
    pub axes: Vec<([u8; 4], f32)>,
}
pub fn runs<'a>(spec: &'a Spec, lib: &'a Library) -> Result<Vec<Run<'a>>> {
    let p = &spec.layout.pairing;
    let primary = &spec.item;
    let latin = p.latin.as_ref().unwrap_or(primary);
    let digits = p.digits.as_ref().unwrap_or(if p.digits_follow_primary {
        primary
    } else {
        latin
    });
    let mut parts = Vec::new();
    let mut last = primary;
    let mut start = 0;
    if p.enabled {
        for (i, g) in spec.layout.text.grapheme_indices(true) {
            let Some(c) = g.chars().next() else { continue };
            let chosen = if c.is_ascii_digit() {
                digits
            } else if c.is_ascii_alphabetic()
                || matches!(c,'\u{00c0}'..='\u{024f}'|'\u{1e00}'..='\u{1eff}')
            {
                latin
            } else if c.is_whitespace() || matches!(c, '“' | '”' | '‘' | '’' | '—' | '…')
            {
                last
            } else if c.is_ascii_punctuation() && !p.punctuation_follows_primary {
                latin
            } else {
                primary
            };
            if !last.same(chosen) {
                if i > start {
                    parts.push((last, &spec.layout.text[start..i]));
                }
                start = i;
                last = chosen;
            }
        }
    }
    parts.push((last, &spec.layout.text[start..]));
    parts
        .into_iter()
        .map(|(item, text)| {
            Ok(Run {
                face: lib.faces.get(&item.id).context("搭配原件缺失")?,
                text,
                axes: item.variations(),
            })
        })
        .collect()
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
    let Ok(bytes) = scan::read_regular(path) else {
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
        let chars: String = self
            .missing_cjk
            .iter()
            .chain(&self.missing_latin)
            .chain(&self.missing_other)
            .take(16)
            .collect();
        format!("{}　{}", parts.join(" · "), chars)
    }
    pub fn count(&self) -> usize {
        self.missing_cjk.len() + self.missing_latin.len() + self.missing_other.len()
    }
    fn merge(&mut self, c: Self) {
        for (to, src) in [
            (&mut self.missing_cjk, c.missing_cjk),
            (&mut self.missing_latin, c.missing_latin),
            (&mut self.missing_other, c.missing_other),
        ] {
            for ch in src {
                if !to.contains(&ch) {
                    to.push(ch);
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreviewBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub software: bool,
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

fn configure<'a>(
    bytes: &'a [u8],
    index: u32,
    axes: &[([u8; 4], f32)],
) -> Result<rustybuzz::Face<'a>> {
    let mut face = rustybuzz::Face::from_slice(bytes, index).context("无法读取字面")?;
    if !axes.is_empty() {
        face.set_variations(
            &axes
                .iter()
                .map(|&(tag, value)| rustybuzz::Variation {
                    tag: Tag::from_bytes(&tag),
                    value,
                })
                .collect::<Vec<_>>(),
        );
    }
    Ok(face)
}
pub fn check(f: &FontFace, text: &str, axes: &[([u8; 4], f32)]) -> Result<GlyphCoverage> {
    ensure!(!text.trim().is_empty(), "请先输入试字文案");
    scan::mapped(&f.path, |bytes| {
        Ok(measure_coverage(
            &configure(bytes, f.face_index, axes)?,
            &text.lines().collect::<Vec<_>>(),
        ))
    })
}
pub fn render(spec: &Spec, lib: &Library) -> Result<(PreviewBitmap, Option<GlyphCoverage>)> {
    ensure!(!spec.layout.text.trim().is_empty(), "输入文案后即可试字");
    let pieces = runs(spec, lib)?;
    let mut combined = GlyphCoverage::default();
    if spec.layout.pairing.enabled {
        for run in &pieces {
            if !run.text.trim().is_empty() {
                combined.merge(check(run.face, run.text, &run.axes)?);
            }
        }
    }
    match crate::dwrite::render_directwrite(spec, &pieces) {
        Ok(b) => Ok((
            PreviewBitmap {
                width: b.width,
                height: b.height,
                rgba: b.rgba,
                software: false,
            },
            spec.layout.pairing.enabled.then_some(combined),
        )),
        Err(e) if pieces.len() > 1 => Err(e),
        Err(_) => {
            let run = &pieces[0];
            scan::mapped(&run.face.path, |b| {
                let face = configure(b, run.face.face_index, &run.axes)?;
                Ok((
                    render_software(&face, &run.text.lines().collect::<Vec<_>>(), spec)?,
                    spec.layout.pairing.enabled.then_some(combined),
                ))
            })
        }
    }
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
                && !ch.is_control()
                && seen_missing.insert(ch)
            {
                if ('\u{4E00}'..='\u{9FFF}').contains(&ch)
                    || ('\u{3400}'..='\u{4DBF}').contains(&ch)
                    || ('\u{20000}'..='\u{323af}').contains(&ch)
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
    spec: &Spec,
) -> Result<PreviewBitmap> {
    let font_size = spec.layout.size;
    let max_width = spec.width;
    let upem = rb_face.units_per_em().max(1) as f32;
    let scale = font_size / upem;
    let ascender = (rb_face.ascender() as f32 * scale).max(font_size * 0.8);
    let line_height = font_size * spec.layout.leading;

    let width = max_width.clamp(180, 2560);
    let height =
        ((lines.len() as f32 * line_height + PADDING * 2.0).ceil() as u32).clamp(64, spec.height);

    let ([r, g, b], fg) = spec.colors();
    let bg = [r, g, b, 255];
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

        let advance: f32 = positions
            .iter()
            .map(|p| p.x_advance as f32 * scale + spec.layout.tracking)
            .sum();
        let mut pen_x = match spec.layout.align {
            1 => (width as f32 - advance) * 0.5,
            2 => width as f32 - advance - PADDING,
            _ => PADDING,
        }
        .max(PADDING);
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

            pen_x += pos.x_advance as f32 * scale + spec.layout.tracking;
            if pen_x > width as f32 - PADDING {
                break;
            }
        }
    }

    Ok(PreviewBitmap {
        width,
        height,
        rgba,
        software: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_core::FontOrigin;
    #[test]
    fn last_character_and_combining_clusters_are_checked() {
        let path = Path::new(r"C:\Windows\Fonts\segoeui.ttf");
        let face = scan::scan_single_file(path, "ttf", FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let c = check(&face, "ABCDEFGHIJKLMNOPQRSTUVWXYZ12汉\n另", &[]).unwrap();
        assert_eq!(c.missing_cjk, ['汉', '另']);
        assert!(check(&face, "A\u{301} café", &[]).unwrap().is_complete());
    }
    #[test]
    fn collection_selection_changes_real_directwrite_output() {
        let path = Path::new(r"C:\Windows\Fonts\msgothic.ttc");
        if !path.is_file() {
            return;
        }
        let faces = scan::scan_single_file(path, "ttc", FontOrigin::Folder).unwrap();
        let bitmap = |f: &FontFace| {
            render_face_preview(
                f,
                "Wi il AV 0123 ABC",
                40.,
                650,
                false,
                RenderBackend::DirectWrite,
                &[],
            )
        };
        assert_ne!(
            bitmap(&faces[0]).unwrap().rgba,
            bitmap(&faces[2]).unwrap().rgba
        );
        let mut invalid = faces[0].clone();
        invalid.face_index = 500;
        assert!(bitmap(&invalid).is_err());
    }
    #[test]
    fn pairing_preserves_text_and_reports_the_actual_companion() {
        let path = Path::new(r"C:\Windows\Fonts\segoeui.ttf");
        let face = scan::scan_single_file(path, "ttf", FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let other = scan::scan_single_file(
            Path::new(r"C:\Windows\Fonts\arial.ttf"),
            "ttf",
            FontOrigin::Folder,
        )
        .unwrap()
        .remove(0);
        let mut lib = Library::default();
        lib.extend([face.clone(), other.clone()]);
        let mut spec = Spec {
            item: Instance::of(&face),
            layout: Typeset {
                text: "中，A\u{301}Bc 25。".into(),
                ..Default::default()
            },
            width: 500,
            height: 200,
            dark: false,
        };
        spec.layout.pairing.enabled = true;
        spec.layout.pairing.latin = Some(Instance::of(&other));
        let pieces = runs(&spec, &lib).unwrap();
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[1].face.id, other.id);
        assert_eq!(pieces[1].text, "A\u{301}Bc 25");
        assert_eq!(
            pieces.iter().map(|p| p.text).collect::<String>(),
            spec.layout.text
        );
        let (bmp, coverage) = render(&spec, &lib).unwrap();
        assert!(!bmp.software);
        assert_eq!(coverage.unwrap().missing_cjk, ['中']);
    }
    enum RenderBackend {
        DirectWrite,
    }
    fn render_face_preview(
        face: &FontFace,
        text: &str,
        size: f32,
        width: u32,
        dark: bool,
        _: RenderBackend,
        axes: &[([u8; 4], f32)],
    ) -> Result<crate::dwrite::DirectWriteBitmap> {
        let spec = Spec {
            item: Instance::of(face),
            layout: Typeset {
                text: text.into(),
                size,
                ..Typeset::default()
            },
            width,
            height: 900,
            dark,
        };
        crate::dwrite::render_directwrite(
            &spec,
            &[Run {
                face,
                text,
                axes: axes.to_vec(),
            }],
        )
    }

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
            ..FontFace::default()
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
        assert!(
            check(&face, "Hello DirectWrite 123", &[])
                .unwrap()
                .is_complete()
        );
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
            ..FontFace::default()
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
            ..FontFace::default()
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
