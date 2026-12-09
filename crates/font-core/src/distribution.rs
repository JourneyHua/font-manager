//! Official distribution/locale classification, independent of glyph coverage.
//!
//! These helpers do not modify family names or IDs. In particular, SC/TC/HK
//! remain part of family identity when linking catalog and installed families.
//! Unknown metadata is not evidence for either presence or absence of characters.

use crate::model::{CatalogFamily, FontFace};
use serde::{Deserialize, Serialize};

/// Show alongside distribution filters, separately from actual glyph coverage.
pub const CHARACTER_SUPPORT_NOTE: &str = "发行地区表示官方版本或地区字形约定，不代表实际字符支持；字符支持请以字形预览和逐字符覆盖检测为准。";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DistributionRegion {
    SimplifiedChinese,
    TraditionalChineseTaiwan,
    TraditionalChineseHongKong,
    Japanese,
    Korean,
    PanCjk,
    Unknown,
}

impl DistributionRegion {
    pub const ALL: [Self; 7] = [
        Self::SimplifiedChinese,
        Self::TraditionalChineseTaiwan,
        Self::TraditionalChineseHongKong,
        Self::Japanese,
        Self::Korean,
        Self::PanCjk,
        Self::Unknown,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SimplifiedChinese => "简体中文",
            Self::TraditionalChineseTaiwan => "台湾繁体",
            Self::TraditionalChineseHongKong => "香港繁体",
            Self::Japanese => "日文",
            Self::Korean => "韩文",
            Self::PanCjk => "泛中日韩",
            Self::Unknown => "发行地区待核实",
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::SimplifiedChinese => "SC",
            Self::TraditionalChineseTaiwan => "TC",
            Self::TraditionalChineseHongKong => "HK",
            Self::Japanese => "JP",
            Self::Korean => "KR",
            Self::PanCjk => "panCJK",
            Self::Unknown => "unknown",
        }
    }
}

/// Classify a catalog distribution without changing its identity or claiming coverage.
///
/// Precise regional package names/files take precedence over broad subset tags:
/// Source Han's catalog metadata may list both Chinese subsets even for its
/// Japanese, Korean and Hong Kong packages. Multiple explicitly bundled regional
/// files produce multiple regions, never an inferred pan-CJK coverage claim.
/// An unclassified family returns `[DistributionRegion::Unknown]`.
pub fn catalog_regions(family: &CatalogFamily) -> Vec<DistributionRegion> {
    let mut regions = Vec::new();
    regions.extend(conventional_region(&family.name, false));
    regions.extend(source_han_package_region(&family.name));
    for file in &family.files {
        regions.extend(file_region(&file.path));
    }
    if regions.is_empty() {
        regions.extend(family.subsets.iter().filter_map(|tag| subset_region(tag)));
    }
    finish(regions)
}

/// Alias for callers that present catalog entries as families.
pub fn family_regions(family: &CatalogFamily) -> Vec<DistributionRegion> {
    catalog_regions(family)
}

/// Classify a face from exact conventional names, with its file as a fallback.
///
/// A region-specific face inside a known pan-CJK collection retains its region
/// and additionally receives `PanCjk` for the distribution package. Arbitrary
/// TTC files, parent-directory names and `glyph_count` are not regional evidence.
pub fn face_regions(face: &FontFace) -> Vec<DistributionRegion> {
    let mut regions = Vec::new();
    for name in [&face.family, &face.full_name, &face.postscript_name] {
        regions.extend(conventional_region(name, true));
    }
    let file = file_region(&face.path.to_string_lossy());
    if regions.is_empty() || file == Some(DistributionRegion::PanCjk) {
        regions.extend(file);
    }
    finish(regions)
}

impl CatalogFamily {
    pub fn distribution_regions(&self) -> Vec<DistributionRegion> {
        catalog_regions(self)
    }
}

impl FontFace {
    pub fn distribution_regions(&self) -> Vec<DistributionRegion> {
        face_regions(self)
    }
}

fn finish(mut regions: Vec<DistributionRegion>) -> Vec<DistributionRegion> {
    regions.sort_unstable();
    regions.dedup();
    if regions.is_empty() {
        regions.push(DistributionRegion::Unknown);
    }
    regions
}

fn subset_region(tag: &str) -> Option<DistributionRegion> {
    use DistributionRegion::*;
    match tag.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "chinese-simplified" | "zh-hans" | "zh-cn" | "zh-hans-cn" => Some(SimplifiedChinese),
        "chinese-traditional" | "chinese-taiwan" | "zh-tw" | "zh-hant-tw" => {
            Some(TraditionalChineseTaiwan)
        }
        "chinese-hongkong"
        | "chinese-hong-kong"
        | "chinese-traditional-hongkong"
        | "chinese-traditional-hong-kong"
        | "zh-hk"
        | "zh-hant-hk" => Some(TraditionalChineseHongKong),
        "japanese" | "ja" | "ja-jp" => Some(Japanese),
        "korean" | "ko" | "ko-kr" => Some(Korean),
        "pan-cjk" | "pancjk" => Some(PanCjk),
        _ => None,
    }
}

// Restrict SC/TC/etc. to these naming conventions. An arbitrary family ending
// in SC often means small capitals, not Simplified Chinese. Only known style
// suffixes may follow the region; a loose starts_with match would misclassify
// e.g. "Noto Sans Scholar" or a modified family with an unrelated suffix.
fn conventional_region(name: &str, source_han_default: bool) -> Option<DistributionRegion> {
    let key = compact_name(name);
    for root in [
        "notosansmonocjk",
        "notosanscjk",
        "notoserifcjk",
        "notosans",
        "notoserif",
    ] {
        if let Some(rest) = key.strip_prefix(root)
            && let Some(region) = regional_suffix(rest, false)
        {
            return Some(region);
        }
    }
    for root in ["sourcehansanshw", "sourcehansans", "sourcehanserif"] {
        if let Some(rest) = key.strip_prefix(root) {
            if let Some(region) = regional_suffix(rest, true) {
                return Some(region);
            }
            // The unsuffixed Source Han OTF/face is the Japanese convention;
            // the unsuffixed *catalog family* can instead be a multi-region bundle.
            if source_han_default && style_suffix(rest) {
                return Some(DistributionRegion::Japanese);
            }
        }
    }
    None
}

fn regional_suffix(rest: &str, source_han: bool) -> Option<DistributionRegion> {
    use DistributionRegion::*;
    for (code, region) in [
        ("sc", SimplifiedChinese),
        ("tc", TraditionalChineseTaiwan),
        ("hk", TraditionalChineseHongKong),
        ("jp", Japanese),
        ("kr", Korean),
    ] {
        if rest.strip_prefix(code).is_some_and(style_suffix) {
            return Some(region);
        }
    }
    if source_han {
        for (code, region) in [
            ("cn", SimplifiedChinese),
            ("tw", TraditionalChineseTaiwan),
            ("hc", TraditionalChineseHongKong),
            ("k", Korean),
        ] {
            if rest.strip_prefix(code).is_some_and(style_suffix) {
                return Some(region);
            }
        }
    }
    None
}

fn style_suffix(rest: &str) -> bool {
    // Source Han VF PostScript names combine the technology marker and default
    // style, e.g. SourceHanSansSCVF-ExtraLight inside the multi-region TTC.
    let rest = rest
        .strip_prefix("variable")
        .or_else(|| rest.strip_prefix("vf"))
        .unwrap_or(rest);
    matches!(
        rest,
        "" | "regular"
            | "normal"
            | "thin"
            | "extralight"
            | "light"
            | "demilight"
            | "medium"
            | "semibold"
            | "bold"
            | "extrabold"
            | "heavy"
            | "black"
            | "italic"
            | "bolditalic"
    )
}

fn compact_name(name: &str) -> String {
    // Official variable font file names append axis tags such as [wght].
    // Preserve other suffixes (including localized text) so an unknown modified
    // family cannot accidentally become an exact conventional family name.
    let plain = name
        .strip_suffix(']')
        .and_then(|without_end| without_end.rsplit_once('['))
        .filter(|(_, axes)| {
            axes.split(',')
                .all(|axis| matches!(axis.trim(), "wght" | "wdth" | "opsz" | "slnt" | "ital"))
        })
        .map_or(name, |(plain, _)| plain);
    plain
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn file_region(path: &str) -> Option<DistributionRegion> {
    // Never infer a region from an arbitrary enclosing directory or URL query.
    let name = path.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let (_, extension) = name.rsplit_once('.')?;
    if !matches!(extension, "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2") {
        return None;
    }
    let collection = matches!(extension, "ttc" | "otc");
    let mut stem = name.as_str();
    while let Some((base, ext)) = stem.rsplit_once('.') {
        if !matches!(ext, "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2") {
            break;
        }
        stem = base;
    }
    if collection {
        let key = compact_name(stem);
        for root in [
            "sourcehansanshw",
            "sourcehansans",
            "sourcehanserif",
            "notosansmonocjk",
            "notosanscjk",
            "notoserifcjk",
        ] {
            if key.strip_prefix(root).is_some_and(style_suffix) {
                return Some(DistributionRegion::PanCjk);
            }
        }
    }
    conventional_region(stem, true)
}

fn source_han_package_region(name: &str) -> Option<DistributionRegion> {
    use DistributionRegion::*;
    let (family, package) = name.split_once('—')?;
    if !matches!(
        family.trim(),
        "Source Han Sans"
            | "Source Han Sans 思源黑体"
            | "Source Han Sans 思源黑體"
            | "Source Han Serif"
            | "Source Han Serif 思源宋体"
            | "Source Han Serif 思源宋體"
    ) {
        return None;
    }
    match package.rsplit('·').next()?.trim() {
        "Japanese" | "JapaneseHW" | "JP" => Some(Japanese),
        "Korean" | "KoreanHW" | "KR" => Some(Korean),
        "SimplifiedChinese" | "SimplifiedChineseHW" | "CN" => Some(SimplifiedChinese),
        "TraditionalChinese" | "TraditionalChineseHW" | "TW" => Some(TraditionalChineseTaiwan),
        "TraditionalChineseHK" | "TraditionalChineseHKHW" | "HK" => {
            Some(TraditionalChineseHongKong)
        }
        "OTC" => Some(PanCjk),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CatalogFile, FontOrigin, LicenseKind};
    use std::path::PathBuf;

    fn family(name: &str, subsets: &[&str], paths: &[&str]) -> CatalogFamily {
        CatalogFamily {
            id: format!("fixture:{name}"),
            name: name.into(),
            category: String::new(),
            designer: String::new(),
            subsets: subsets.iter().map(|s| (*s).into()).collect(),
            source_url: String::new(),
            license_kind: LicenseKind::Unknown,
            license_url: String::new(),
            license_text: None,
            files: paths
                .iter()
                .map(|path| CatalogFile {
                    path: (*path).into(),
                    download_url: String::new(),
                    style: String::new(),
                    sha256: None,
                })
                .collect(),
            commit: None,
            updated_at: String::new(),
        }
    }

    fn face(name: &str, path: &str) -> FontFace {
        FontFace {
            id: "fixture-face".into(),
            path: PathBuf::from(path),
            face_index: 0,
            family: name.into(),
            subfamily: "Regular".into(),
            full_name: name.into(),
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

    #[test]
    fn official_subsets_distinguish_taiwan_hong_kong_and_simplified() {
        use DistributionRegion::*;
        for (tag, expected) in [
            ("chinese-simplified", SimplifiedChinese),
            ("chinese-traditional", TraditionalChineseTaiwan),
            ("chinese-hongkong", TraditionalChineseHongKong),
            ("zh-Hant-HK", TraditionalChineseHongKong),
            ("japanese", Japanese),
            ("korean", Korean),
            ("pan-cjk", PanCjk),
        ] {
            assert_eq!(
                catalog_regions(&family("Fixture", &[tag], &[])),
                vec![expected],
                "{tag}"
            );
        }
        assert_eq!(
            catalog_regions(&family("Fixture", &["chinese", "zh-Hant", "cjk"], &[])),
            vec![Unknown]
        );
    }

    #[test]
    fn small_caps_and_unrelated_suffixes_are_not_chinese() {
        for name in [
            "Alegreya SC",
            "Cormorant SC",
            "Unifraktur SC",
            "SC",
            "Noto Sans Scholar",
            "Noto Sans SC Small Caps",
            "Source Han Sans Scribble",
            "Source Han Sans SC 衍生体",
            "Source Han Sans SC [Unknown]",
            "Source Han SansCustom — OTF · JP",
        ] {
            assert_eq!(
                catalog_regions(&family(name, &["latin"], &[])),
                vec![DistributionRegion::Unknown],
                "{name}"
            );
            assert_eq!(
                face_regions(&face(name, "SC/unknown.ttf")),
                vec![DistributionRegion::Unknown],
                "{name}"
            );
        }
    }

    #[test]
    fn conventional_names_keep_each_region_distinct() {
        use DistributionRegion::*;
        for (name, expected) in [
            ("Noto Sans SC", SimplifiedChinese),
            ("Noto Serif CJK TC", TraditionalChineseTaiwan),
            ("Noto Sans HK", TraditionalChineseHongKong),
            ("Noto Sans JP", Japanese),
            ("Noto Serif KR", Korean),
            ("Source Han Sans SC", SimplifiedChinese),
            ("Source Han Serif TC", TraditionalChineseTaiwan),
            ("Source Han Sans HC", TraditionalChineseHongKong),
            ("SourceHanSansHWHC-Regular", TraditionalChineseHongKong),
            ("SourceHanSansK-Bold", Korean),
            ("Source Han Serif JP", Japanese),
        ] {
            let original = family(name, &[], &[]);
            assert_eq!(original.distribution_regions(), vec![expected], "{name}");
            assert_eq!(original.name, name);
            assert_eq!(original.id, format!("fixture:{name}"));
            assert_eq!(
                face_regions(&face(name, "unknown.ttf")),
                vec![expected],
                "{name}"
            );
        }
    }

    #[test]
    fn specific_source_han_packages_override_broad_chinese_subsets() {
        use DistributionRegion::*;
        for (locale, file, expected) in [
            ("Japanese", "SourceHanSans-Regular.otf", Japanese),
            ("Korean", "SourceHanSansK-Regular.otf", Korean),
            (
                "SimplifiedChinese",
                "SourceHanSansSC-Regular.otf",
                SimplifiedChinese,
            ),
            (
                "TraditionalChinese",
                "SourceHanSansTC-Regular.otf",
                TraditionalChineseTaiwan,
            ),
            (
                "TraditionalChineseHK",
                "SourceHanSansHC-Regular.otf",
                TraditionalChineseHongKong,
            ),
        ] {
            let path = format!("OTF/{locale}/{file}");
            let name = format!("Source Han Sans 思源黑体 — OTF · {locale}");
            assert_eq!(
                catalog_regions(&family(
                    &name,
                    &["chinese-simplified", "chinese-traditional"],
                    &[&path]
                )),
                vec![expected]
            );
            assert_eq!(
                catalog_regions(&family(
                    &name,
                    &["chinese-simplified", "chinese-traditional"],
                    &[]
                )),
                vec![expected]
            );
        }
    }

    #[test]
    fn regional_file_bundles_are_deduplicated_without_claiming_pan_cjk() {
        use DistributionRegion::*;
        let bundle = family(
            "Source Han Sans 思源黑体 — Variable · OTF · Subset",
            &["chinese-simplified", "chinese-traditional"],
            &[
                "SourceHanSansCN-VF.otf",
                "SourceHanSansTW-VF.otf",
                "SourceHanSansHK-VF.otf",
                "SourceHanSansHK-Bold.otf",
            ],
        );
        assert_eq!(
            family_regions(&bundle),
            vec![
                SimplifiedChinese,
                TraditionalChineseTaiwan,
                TraditionalChineseHongKong
            ]
        );
        assert_eq!(
            catalog_regions(&family(
                "Noto Sans SC",
                &[],
                &["ofl/notosanssc/NotoSansSC[wght].ttf"]
            )),
            vec![SimplifiedChinese]
        );
    }

    #[test]
    fn known_pan_cjk_collections_retain_the_faces_regional_identity() {
        use DistributionRegion::*;
        for path in [
            "OTC/SourceHanSans-Regular.ttc",
            "Variable/OTC/SourceHanSerif-VF.otf.ttc",
            "NotoSansCJK-Regular.ttc",
            "NotoSerifCJK.ttc",
        ] {
            assert_eq!(
                catalog_regions(&family("Collection", &[], &[path])),
                vec![PanCjk],
                "{path}"
            );
        }
        assert_eq!(
            face_regions(&face("Noto Sans CJK SC", "NotoSansCJK-Regular.ttc")),
            vec![SimplifiedChinese, PanCjk]
        );
        assert_eq!(
            face_regions(&face("Source Han Sans TC", "SourceHanSans-Regular.ttc")),
            vec![TraditionalChineseTaiwan, PanCjk]
        );
        assert_eq!(face_regions(&face("Fixture", "Fixture.ttc")), vec![Unknown]);
        assert_eq!(
            face_regions(&face("Fixture", "SourceHanSansSC.ttc")),
            vec![SimplifiedChinese]
        );
    }

    #[test]
    fn localized_variable_collection_faces_use_exact_postscript_region() {
        use DistributionRegion::*;
        for (family, postscript, region) in [
            (
                "思源黑体 VF",
                "SourceHanSansSCVF-ExtraLight",
                SimplifiedChinese,
            ),
            (
                "思源黑體 VF",
                "SourceHanSansTCVF-ExtraLight",
                TraditionalChineseTaiwan,
            ),
            (
                "思源黑體 香港 VF",
                "SourceHanSansHCVF-ExtraLight",
                TraditionalChineseHongKong,
            ),
        ] {
            let mut local = face(family, "SourceHanSans-VF.otf.ttc");
            local.postscript_name = postscript.into();
            assert_eq!(face_regions(&local), vec![region, PanCjk], "{postscript}");
        }
        assert_eq!(
            face_regions(&face("SourceHanSansSCVF-Custom", "Fixture.ttf")),
            vec![Unknown]
        );
        assert_eq!(
            face_regions(&face("SourceHanSansSCVFVF", "Fixture.ttf")),
            vec![Unknown]
        );
    }

    #[test]
    fn glyph_count_and_unknown_metadata_do_not_imply_support() {
        let mut unknown = face("Fixture", "panCJK/Fixture.ttc");
        unknown.glyph_count = u16::MAX;
        assert_eq!(
            unknown.distribution_regions(),
            vec![DistributionRegion::Unknown]
        );
        unknown.glyph_count = 0;
        assert_eq!(
            unknown.distribution_regions(),
            vec![DistributionRegion::Unknown]
        );
        let sc = face("Noto Sans SC", "Fixture.ttf");
        assert_eq!(
            sc.distribution_regions(),
            vec![DistributionRegion::SimplifiedChinese]
        );
        assert!(CHARACTER_SUPPORT_NOTE.contains("不代表实际字符支持"));
    }
}
