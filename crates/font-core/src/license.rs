//! Conservative license assessment: file identity and official provenance outrank names.
use crate::model::{
    CatalogFamily, FontFace, LicenseAssessment, LicenseEvidence, LicenseKind, LicenseStatus,
};
use sha2::{Digest, Sha256};

const OFFICIAL_REPOSITORIES: &[&str] = &[
    "google/fonts",
    "notofonts/noto-cjk",
    "adobe-fonts/source-han-sans",
    "adobe-fonts/source-han-serif",
    "lxgw/lxgwwenkai",
];

#[derive(Debug)]
struct OfficialLocation {
    repository: String,
    revision: String,
    path: String,
}

/// Match the exact same pinned official repository policy as font-sources.
/// HTTPS alone, a GitHub-looking suffix, and an arbitrary GitHub owner do not establish trust.
pub fn is_trusted_official_url(url: &str) -> bool {
    official_location(url, false).is_some() || official_location(url, true).is_some()
}

fn official_location(url: &str, raw: bool) -> Option<OfficialLocation> {
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) || url.contains(['\\', '?', '#'])
    {
        return None;
    }
    let (authority, path) = url.strip_prefix("https://")?.split_once('/')?;
    let expected = if raw {
        "raw.githubusercontent.com"
    } else {
        "github.com"
    };
    if authority != expected && authority != format!("{expected}:443") {
        return None;
    }
    let parts: Vec<_> = path.split('/').collect();
    let revision_index = if raw { 2 } else { 3 };
    if parts.len() <= revision_index + 1 || (!raw && parts.get(2) != Some(&"tree")) {
        return None;
    }
    let repository = format!("{}/{}", parts[0], parts[1]).to_ascii_lowercase();
    if !OFFICIAL_REPOSITORIES.contains(&repository.as_str()) {
        return None;
    }
    let revision = parts[revision_index];
    if revision.len() != 40 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let path = parts[revision_index + 1..]
        .iter()
        .map(|part| safe_component(part))
        .collect::<Option<Vec<_>>>()?
        .join("/");
    Some(OfficialLocation {
        repository,
        revision: revision.to_ascii_lowercase(),
        path,
    })
}

fn safe_component(part: &str) -> Option<String> {
    let mut decoded = Vec::new();
    let bytes = part.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let low = (*bytes.get(i + 2)? as char).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    if decoded.is_empty()
        || decoded == "."
        || decoded == ".."
        || decoded.contains(['/', '\\', '%', ':'])
        || decoded.chars().any(|ch| ch.is_control())
    {
        return None;
    }
    Some(decoded)
}

fn valid_provenance(evidence: &LicenseEvidence) -> bool {
    let Some(source) = official_location(&evidence.source_url, false) else {
        return false;
    };
    let Some(download) = official_location(&evidence.download_url, true) else {
        return false;
    };
    source.repository == download.repository
        && source.revision == download.revision
        && evidence.revision.eq_ignore_ascii_case(&source.revision)
        && download.path.starts_with(&format!("{}/", source.path))
        && download.path.rsplit('.').next().is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "ttc" | "otc"
            )
        })
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
fn is_open(kind: LicenseKind) -> bool {
    matches!(
        kind,
        LicenseKind::OfL | LicenseKind::Apache2 | LicenseKind::Ufl
    )
}
/// Only whitespace and ASCII letter case are formatting; punctuation and Unicode remain significant.
fn legal_key(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocumentCheck {
    Complete(LicenseKind),
    Incomplete,
    Uncertain,
    Conflict,
}

/// A document is evaluated as a whole. A known terms substring never grants permission
/// to ignore an unrecognized introduction, appendix, NOTICE, or another license.
fn check_document(text: &str) -> DocumentCheck {
    if text.len() > 1024 * 1024 || text.contains('\0') {
        return DocumentCheck::Uncertain;
    }
    if explicitly_restricted(text) {
        return DocumentCheck::Conflict;
    }
    // Only the complete, byte-bound document is approved here. Unknown clauses,
    // mixed license bodies and notices never inherit another document's review.
    if let Some(kind) = crate::reviewed_documents::classify(text) {
        return DocumentCheck::Complete(kind);
    }
    let mut key = String::new();
    let mut offsets = Vec::new();
    for (index, ch) in text.char_indices().filter(|(_, ch)| !ch.is_whitespace()) {
        let normalized = ch.to_ascii_lowercase();
        key.push(normalized);
        offsets.extend(std::iter::repeat_n(
            (index, index + ch.len_utf8()),
            normalized.len_utf8(),
        ));
    }
    let candidates = [
        (
            LicenseKind::OfL,
            "silopenfontlicenseversion1.1",
            "preamblethegoalsoftheopenfontlicense",
            "otherdealingsinthefontsoftware.",
            "ee324dbd3eb5799cd0eaf00ed86bbffc5b1d3eb1044100260b8b9b420fe64e9d",
        ),
        (
            LicenseKind::Apache2,
            "apachelicenseversion2.0",
            "termsandconditionsforuse,reproduction,anddistribution",
            "endoftermsandconditions",
            "d47178ca431605fdd919e3aa37b079e6dc3272ec65ac5ba0b18a574236e65233",
        ),
        (
            LicenseKind::Ufl,
            "ubuntufontlicenceversion1.0",
            "preamblethislicenceallowsthelicensedfonts",
            "otherdealingsinthefontsoftware.",
            "c13fc1a8246961d82bac742df0a653fada3c6ad623f908c66fd29a63ba41b66e",
        ),
    ];
    let mut found = Vec::new();
    let mut shaped_but_changed = false;
    for (kind, title, first, last, expected) in candidates {
        if !key.contains(title) {
            continue;
        }
        let Some(start) = key.find(first) else {
            continue;
        };
        let Some(end) = key[start..].find(last).map(|end| start + end + last.len()) else {
            continue;
        };
        if format!("{:x}", Sha256::digest(&key.as_bytes()[start..end])) == expected {
            found.push((kind, offsets[start].0, offsets[end - 1].1));
        } else {
            shaped_but_changed = true;
        }
    }
    if found.len() > 1 {
        return DocumentCheck::Conflict;
    }
    let Some((kind, start, end)) = found.first().copied() else {
        return if shaped_but_changed {
            DocumentCheck::Uncertain
        } else {
            DocumentCheck::Incomplete
        };
    };
    if !recognized_prefix(&text[..start], kind) || !recognized_suffix(&text[end..], kind) {
        return DocumentCheck::Uncertain;
    }
    DocumentCheck::Complete(kind)
}

fn plain_header(text: &str) -> String {
    text.lines()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .filter(|line| !line.chars().all(|ch| matches!(ch, '-' | '=' | '_' | ' ')))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_ascii_suffix<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    text.get(start..)?
        .eq_ignore_ascii_case(suffix)
        .then(|| text[..start].trim_end())
}

fn recognized_prefix(text: &str, kind: LicenseKind) -> bool {
    let text = plain_header(text);
    let titles: &[&str] = match kind {
        LicenseKind::OfL => &[
            "SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007",
            "SIL OPEN FONT LICENSE Version 1.1",
        ],
        LicenseKind::Apache2 => &[
            "Apache License Version 2.0, January 2004 http://www.apache.org/licenses/",
            "Apache License Version 2.0, January 2004 https://www.apache.org/licenses/",
        ],
        LicenseKind::Ufl => &["UBUNTU FONT LICENCE Version 1.0"],
        _ => return false,
    };
    let Some(mut prefix) = titles
        .iter()
        .find_map(|title| strip_ascii_suffix(&text, title))
    else {
        return false;
    };
    if kind == LicenseKind::OfL {
        for url in [
            "http://scripts.sil.org/OFL",
            "https://scripts.sil.org/OFL",
            "https://openfontlicense.org",
        ] {
            let introduction = format!(
                "This Font Software is licensed under the SIL Open Font License, Version 1.1. This license is copied below, and is also available with a FAQ at: {url}"
            );
            if let Some(before) = strip_ascii_suffix(prefix, &introduction) {
                prefix = before;
                break;
            }
        }
    }
    copyright_notices(prefix)
}

fn copyright_notices(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    // These are ownership fields, not free-form paragraphs. Do not accept arbitrary
    // continuation text merely because its first line happens to start with Copyright.
    let mut remaining = text;
    loop {
        let lower = remaining.to_ascii_lowercase();
        if !lower.starts_with("copyright ") {
            return false;
        }
        let next = lower[10..].find("copyright ").map(|index| index + 10);
        let notice = next.map_or(remaining, |index| &remaining[..index]);
        if !copyright_notice(notice) {
            return false;
        }
        let Some(index) = next else { return true };
        remaining = &remaining[index..];
    }
}

fn copyright_notice(text: &str) -> bool {
    let mut text = text[9..].trim();
    if let Some(rest) = text
        .strip_prefix("(c)")
        .or_else(|| text.strip_prefix("(C)"))
        .or_else(|| text.strip_prefix('©'))
    {
        text = rest.trim_start();
    }
    let year_end = text.find(|ch: char| !ch.is_ascii_digit() && !matches!(ch, '-' | ',' | ' '));
    let Some(year_end) = year_end else {
        return false;
    };
    let years = &text[..year_end];
    if !years
        .as_bytes()
        .windows(4)
        .any(|part| part.iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let mut owner = text[year_end..].trim();
    if let Some(before) = strip_ascii_suffix(owner, "All rights reserved.") {
        owner = before;
    }
    // The known Adobe trademark notice is attribution, not an extra permission grant.
    if let Some(before) = strip_ascii_suffix(
        owner,
        "Source is a trademark of Adobe in the United States and/or other countries.",
    ) {
        owner = before;
    }
    let lower = owner.to_ascii_lowercase();
    if let Some(index) = lower.find("with reserved font name ") {
        let name = owner[index + "with reserved font name ".len()..]
            .trim()
            .trim_end_matches('.');
        let name = if name.len() >= 2
            && ((name.starts_with('\'') && name.ends_with('\''))
                || (name.starts_with('"') && name.ends_with('"')))
        {
            &name[1..name.len() - 1]
        } else {
            name
        };
        if !attribution_name(name) {
            return false;
        }
        owner = owner[..index].trim().trim_end_matches(',').trim();
    }
    if owner.ends_with(')') {
        let Some(index) = owner.rfind('(') else {
            return false;
        };
        let contact = &owner[index + 1..owner.len() - 1];
        if !(contact.starts_with("http://") || contact.starts_with("https://"))
            || contact.chars().any(|ch| {
                !ch.is_ascii() || ch.is_control() || matches!(ch, '[' | ']' | ';' | '"' | '(' | ')')
            })
            || contact.split_whitespace().any(|part| {
                !(part.starts_with("http://")
                    || part.starts_with("https://")
                    || part == "|"
                    || part.contains('@'))
            })
        {
            return false;
        }
        owner = owner[..index].trim();
    }
    recognized_owner(owner.trim_end_matches('.'))
}

fn recognized_owner(owner: &str) -> bool {
    // Exact ownership fields read in the official ABeeZee, Abel, Source Han and
    // LXGW/Klee documents. New owners need review; title case alone proves nothing.
    [
        "The ABeeZee Project Authors",
        "Matthew Desmond",
        "Adobe",
        "The Klee Project Authors",
    ]
    .iter()
    .any(|known| owner.eq_ignore_ascii_case(known))
}

fn attribution_name(text: &str) -> bool {
    if text.is_empty() || text.len() > 200 {
        return false;
    }
    let reserved = [
        "commercial",
        "personal",
        "only",
        "permission",
        "restricted",
        "license",
        "licence",
        "terms",
        "requires",
        "require",
        "must",
        "shall",
        "may",
        "use",
        "usage",
        "additional",
        "unless",
        "except",
        "subject",
        "purchase",
        "paid",
        "prohibited",
        "forbidden",
        "redistribution",
        "resale",
        "allowed",
        "exclusively",
    ];
    text.split_whitespace().all(|word| {
        let lower = word.to_ascii_lowercase();
        !lower
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|part| reserved.contains(&part))
            && (matches!(word, "and" | "of" | "the" | "&")
                || word
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_uppercase() || ch.is_ascii_digit()))
            && word
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '\'' | '.' | '&'))
    })
}

fn recognized_suffix(text: &str, kind: LicenseKind) -> bool {
    let key = legal_key(text);
    if key.is_empty() {
        return true;
    }
    kind == LicenseKind::Apache2
        && format!("{:x}", Sha256::digest(key.as_bytes()))
            == "ca10e7b2b836b775a963e09836d622ca2beeba98d40b00c3bb2f941c968cf619"
}

/// Decode only font-sources' exact wrapper, bind every document to the same official
/// repository/revision, and check every body separately. No terms may cross a boundary.
fn check_evidence_documents(evidence: &LicenseEvidence) -> DocumentCheck {
    let text = &evidence.license_text;
    if text.len() > 1024 * 1024 {
        return DocumentCheck::Uncertain;
    }
    if text.trim().is_empty() {
        return DocumentCheck::Incomplete;
    }
    if !text.contains("=====") {
        // font-sources always retains per-document URL/revision wrappers. A legacy
        // bare body cannot bind its license document to the downloaded font.
        return DocumentCheck::Uncertain;
    }
    let Some(source) = official_location(&evidence.source_url, false) else {
        return DocumentCheck::Uncertain;
    };
    let mut remaining = text.trim_start_matches(char::is_whitespace);
    let mut paths = std::collections::HashSet::new();
    let mut kinds = Vec::new();
    let mut uncertain = false;
    while !remaining.is_empty() {
        let Some((header, rest)) = remaining.split_once('\n') else {
            return DocumentCheck::Uncertain;
        };
        let Some(path) = header
            .trim_end_matches('\r')
            .strip_prefix("===== ")
            .and_then(|line| line.strip_suffix(" ====="))
        else {
            return DocumentCheck::Uncertain;
        };
        let Some((url, rest)) = rest.split_once('\n') else {
            return DocumentCheck::Uncertain;
        };
        let Some(url) = url.trim_end_matches('\r').strip_prefix("Official URL: ") else {
            return DocumentCheck::Uncertain;
        };
        let Some((revision, rest)) = rest.split_once('\n') else {
            return DocumentCheck::Uncertain;
        };
        let Some(revision) = revision.trim_end_matches('\r').strip_prefix("Revision: ") else {
            return DocumentCheck::Uncertain;
        };
        let Some((blank, rest)) = rest.split_once('\n') else {
            return DocumentCheck::Uncertain;
        };
        if !blank.trim_end_matches('\r').is_empty() {
            return DocumentCheck::Uncertain;
        }
        let Some(location) = official_location(url, true) else {
            return DocumentCheck::Uncertain;
        };
        let parent = location
            .path
            .rsplit_once('/')
            .map_or("", |(parent, _)| parent);
        let filename = location
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let license_file = matches!(
            filename.as_str(),
            "OFL.TXT"
                | "OFL"
                | "LICENSE"
                | "LICENSE.TXT"
                | "LICENSE.MD"
                | "LICENCE"
                | "LICENCE.TXT"
                | "NOTICE"
                | "NOTICE.TXT"
                | "UFL.TXT"
        ) || filename.starts_with("LICENSE-");
        if location.repository != source.repository
            || location.revision != source.revision
            || !revision.eq_ignore_ascii_case(&source.revision)
            || location.path != path
            || !(if source.repository == "google/fonts" {
                parent == source.path
            } else {
                parent.is_empty()
                    || parent == source.path
                    || source.path.starts_with(&format!("{parent}/"))
            })
            || !license_file
            || !paths.insert(path.to_ascii_lowercase())
            || paths.len() > 64
        {
            return DocumentCheck::Uncertain;
        }
        let end = rest.find("\n=====").map_or(rest.len(), |index| index + 1);
        match check_document(&rest[..end]) {
            DocumentCheck::Complete(kind) => {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            DocumentCheck::Conflict => return DocumentCheck::Conflict,
            DocumentCheck::Incomplete | DocumentCheck::Uncertain => uncertain = true,
        }
        remaining = &rest[end..];
    }
    if kinds.len() > 1 {
        DocumentCheck::Conflict
    } else if uncertain || kinds.is_empty() {
        DocumentCheck::Uncertain
    } else {
        DocumentCheck::Complete(kinds[0])
    }
}

#[cfg(test)]
fn complete_open_license(text: &str) -> Option<LicenseKind> {
    match check_document(text) {
        DocumentCheck::Complete(kind) => Some(kind),
        _ => None,
    }
}

fn explicitly_restricted(text: &str) -> bool {
    let text: String = text
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    [
        "personaluseonly",
        "notforcommercialuse",
        "noncommercialuseonly",
        "仅限个人",
        "禁止商用",
        "不得商用",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
}

fn metadata_kind(face: &FontFace) -> LicenseKind {
    let text = format!(
        "{} {}",
        face.license_text.as_deref().unwrap_or_default(),
        face.license_url.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    if explicitly_restricted(&text) || text.contains("proprietary") {
        return LicenseKind::Proprietary;
    }
    if text.contains("open font license")
        || text.contains("ofl-1.1")
        || text.contains("openfontlicense.org")
        || text.contains("scripts.sil.org/ofl")
    {
        LicenseKind::OfL
    } else if text.contains("apache") && (text.contains("2.0") || text.contains("license-2")) {
        LicenseKind::Apache2
    } else if text.contains("ubuntu font licen") {
        LicenseKind::Ufl
    } else if text.contains("all rights reserved") {
        // A copyright reservation can coexist with an explicit open license.
        LicenseKind::Proprietary
    } else {
        LicenseKind::Unknown
    }
}

fn family_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Only an exact file hash with pinned official provenance and complete standard terms can verify.
/// A family-name match, embedded metadata, or embedding fsType can never establish commercial rights.
pub fn assess(
    face: &FontFace,
    evidence: &[LicenseEvidence],
    catalog: &[CatalogFamily],
) -> LicenseAssessment {
    let mut reasons = Vec::new();
    let mut verified = Vec::new();
    let mut has_additional_permission = false;
    let mut conflict = false;
    let mut uncertain = false;
    let mut source_url = None;
    let mut evidence_hint = LicenseKind::Unknown;
    let metadata = metadata_kind(face);
    if face
        .license_text
        .as_deref()
        .is_some_and(|text| matches!(check_document(text), DocumentCheck::Uncertain))
    {
        uncertain = true;
        reasons.push(
            "字体内嵌的完整许可含未识别附加内容；需核对其与官方证据是否适用同一版本。".into(),
        );
    }
    for item in evidence {
        let exact = is_sha256(&face.sha256)
            && is_sha256(&item.sha256)
            && item.sha256.eq_ignore_ascii_case(&face.sha256);
        if !exact {
            if family_key(&item.family) == family_key(&face.family) {
                reasons.push("同名字体的证据 SHA-256 不匹配；可能是不同版本、变体或修改版，不能继承其授权结论。".into());
            }
            continue;
        }
        if !valid_provenance(item) {
            reasons.push(
                "匹配文件指纹的证据缺少受信官方仓库、固定提交或一致的目录绑定，不能用于核实。"
                    .into(),
            );
            continue;
        }
        if source_url.is_none() {
            source_url = Some(item.source_url.clone());
        }
        let document = check_evidence_documents(item);
        if let DocumentCheck::Complete(kind) = document {
            if item.license_kind != kind {
                conflict = true;
                reasons.push("官方证据的许可标签与完整许可正文不一致，需要核对原始记录。".into());
            } else {
                if !verified.contains(&kind) {
                    verified.push(kind);
                }
                if item.license_text.contains("[ADDITIONAL PERMISSION]") {
                    has_additional_permission = true;
                }
            }
        } else {
            if document == DocumentCheck::Uncertain {
                uncertain = true;
                reasons.push("官方证据含未识别的前后附加条款、文档或异常边界；需核对全部适用条款，暂不标记已核实开放。".into());
            }
            if document == DocumentCheck::Conflict && is_open(item.license_kind) {
                conflict = true;
                reasons.push("证据声称开放许可，但正文含使用限制或不同完整许可；需核实适用范围及双重许可条件。".into());
            }
            if evidence_hint != LicenseKind::Unknown
                && item.license_kind != LicenseKind::Unknown
                && evidence_hint != item.license_kind
            {
                conflict = true;
                reasons.push(
                    "同一文件指纹的官方记录存在不一致的许可声明，需核对完整适用条款。".into(),
                );
            }
            if evidence_hint == LicenseKind::Unknown
                || item.license_kind == LicenseKind::Proprietary
            {
                evidence_hint = item.license_kind;
            }
            reasons.push(
                "证据正文未通过完整标准许可条款校验；标签、链接和许可片段不足以核实开放授权。"
                    .into(),
            );
        }
    }
    if verified.len() > 1 {
        conflict = true;
        reasons.push("同一文件指纹存在不同开放许可结论；需核实适用范围或双重许可条件。".into());
    }
    let verified_kind = verified.first().copied();
    if let Some(kind) = verified_kind {
        if metadata != LicenseKind::Unknown && metadata != kind {
            conflict = true;
            reasons.push("字体内嵌许可信息与官方文件证据不一致，需要核实版本及适用条款。".into());
        }
        if evidence_hint == LicenseKind::Proprietary {
            conflict = true;
            reasons.push("同一指纹的官方记录同时包含专有授权声明，需核实适用范围。".into());
        }
    }
    if metadata != LicenseKind::Unknown
        && evidence_hint != LicenseKind::Unknown
        && metadata != evidence_hint
    {
        conflict = true;
        reasons.push("字体元数据与匹配指纹的官方许可声明不同；需核对版本及完整条款。".into());
    }
    let family = family_key(&face.family);
    let mut inferred = if metadata != LicenseKind::Unknown {
        metadata
    } else {
        evidence_hint
    };
    for entry in catalog
        .iter()
        .filter(|entry| !family.is_empty() && family_key(&entry.name) == family)
    {
        if entry
            .files
            .iter()
            .any(|file| file.sha256.as_deref().is_some_and(is_sha256))
            && !entry.files.iter().any(|file| {
                file.sha256
                    .as_deref()
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(&face.sha256))
            })
        {
            reasons.push(
                "目录中的同名字体文件指纹与本机文件不同；目录许可只作线索，不能证明当前版本。"
                    .into(),
            );
        }
        if is_open(entry.license_kind) {
            if inferred == LicenseKind::Unknown {
                inferred = entry.license_kind;
            }
            if source_url.is_none() && is_trusted_official_url(&entry.source_url) {
                source_url = Some(entry.source_url.clone());
            }
            reasons.push("名称与开放字体目录相符，但名称与目录元数据只能提供疑似线索。".into());
        } else if entry.license_kind == LicenseKind::Proprietary && inferred == LicenseKind::Unknown
        {
            inferred = LicenseKind::Proprietary;
        }
    }
    let kind = if uncertain {
        LicenseKind::Unknown
    } else {
        verified_kind.unwrap_or(inferred)
    };
    let status = if conflict {
        LicenseStatus::Conflict
    } else if uncertain {
        LicenseStatus::Unknown
    } else if verified_kind.is_some() {
        LicenseStatus::VerifiedOpen
    } else if inferred == LicenseKind::Proprietary {
        LicenseStatus::NeedsEntitlement
    } else if is_open(inferred) {
        LicenseStatus::InferredOpen
    } else {
        LicenseStatus::Unknown
    };
    match status {
        LicenseStatus::VerifiedOpen => reasons.push(
            "文件 SHA-256 与固定官方提交证据一致，且完整开放许可正文通过标准条款校验。".into(),
        ),
        LicenseStatus::InferredOpen => {
            reasons.push("尚缺当前字体文件的可信完整授权证据，请核对官方版本和许可正文。".into())
        }
        LicenseStatus::NeedsEntitlement => reasons.push(
            "专有或受限许可需要核实你的购买、订阅或组织授权及具体用途；此状态不等于禁止使用。"
                .into(),
        ),
        LicenseStatus::Unknown => reasons.push("授权信息不足；未找到证据不等于禁止使用。".into()),
        LicenseStatus::Conflict => {}
    }
    let mut conditions = match kind {
        LicenseKind::OfL => vec![
            "再分发字体时保留版权和 OFL 正文；字体不得单独销售。".into(),
            "修改版本需遵守保留字体名称规则；字体生成的文档无需采用 OFL。".into(),
            "作者或品牌名称不得擅自用于修改版背书；商标权需另行核对。".into(),
        ],
        LicenseKind::Apache2 => vec![
            "再分发时保留 Apache-2.0 许可和相关 NOTICE；修改文件须作说明。".into(),
            "许可不授予商标权，仍需遵守专利及其他适用条件。".into(),
        ],
        LicenseKind::Ufl => {
            vec!["再分发时保留版权与 Ubuntu Font Licence；修改版遵守改名和同许可要求。".into()]
        }
        LicenseKind::Proprietary => {
            vec!["以你的授权合同核对桌面、网页、应用嵌入、转交及席位范围。".into()]
        }
        LicenseKind::Unknown => Vec::new(),
    };
    if has_additional_permission {
        conditions.push("官方正文包含附加授权及条件，涉及保留名称与网页交付范围；请查看并保留完整附文，不将此结论扩展到修改后的文件。".into());
    }
    if let Some(flags) = face.embedding_flags {
        reasons.push(format!(
            "OS/2 fsType=0x{flags:04X} 仅描述文档嵌入权限，不能证明免费或商业使用权。"
        ));
        if flags & 0x0002 != 0 {
            conditions.push("字体 fsType 标示受限嵌入；嵌入前需核对适用许可与具体授权。".into());
        }
        if flags & 0x0100 != 0 {
            conditions.push("字体 fsType 标示不得子集化。".into());
        }
        if flags & 0x0200 != 0 {
            conditions.push("字体 fsType 标示仅允许位图嵌入。".into());
        }
    }
    reasons.dedup();
    LicenseAssessment {
        status,
        kind,
        reasons,
        source_url,
        conditions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CatalogFile, FontOrigin};

    fn face() -> FontFace {
        FontFace {
            id: "id".into(),
            path: "font.ttf".into(),
            face_index: 0,
            family: "Example".into(),
            subfamily: "Regular".into(),
            full_name: "Example Regular".into(),
            postscript_name: String::new(),
            version: "1".into(),
            manufacturer: String::new(),
            license_text: None,
            license_url: None,
            embedding_flags: Some(0),
            sha256: "a".repeat(64),
            origin: FontOrigin::Folder,
            format: "TTF".into(),
            glyph_count: 2,
            is_variable: false,
        }
    }
    fn evidence() -> LicenseEvidence {
        let revision = "a1".repeat(20);
        LicenseEvidence {
            sha256: "a".repeat(64),
            family: "Example".into(),
            file_path: "font.ttf".into(),
            source_url: format!("https://github.com/google/fonts/tree/{revision}/ofl/example"),
            download_url: format!(
                "https://raw.githubusercontent.com/google/fonts/{revision}/ofl/example/Example.ttf"
            ),
            revision,
            license_kind: LicenseKind::OfL,
            license_text: wrapped("ofl/example/OFL.txt", OFL_FIXTURE),
            acquired_at: "now".into(),
        }
    }
    fn catalog() -> CatalogFamily {
        CatalogFamily {
            id: "example".into(),
            name: "Example".into(),
            category: "sans".into(),
            designer: String::new(),
            subsets: vec![],
            source_url: evidence().source_url,
            license_kind: LicenseKind::OfL,
            license_url: String::new(),
            license_text: Some(OFL_FIXTURE.into()),
            files: vec![CatalogFile {
                path: "Example.ttf".into(),
                download_url: evidence().download_url,
                style: "Regular".into(),
                sha256: Some("b".repeat(64)),
            }],
            commit: Some(evidence().revision),
            updated_at: String::new(),
        }
    }

    #[test]
    fn curated_real_chinese_document_requires_its_exact_complete_text() {
        let original = include_str!("../tests/fixtures/zcool-kuaile-OFL.txt");
        assert_eq!(complete_open_license(original), Some(LicenseKind::OfL));
        let mut item = evidence();
        item.license_text = wrapped("ofl/example/OFL.txt", original);
        assert_eq!(
            assess(&face(), &[item.clone()], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        for text in [
            format!("{original}\nA separate agreement is required for business projects."),
            format!("The accompanying artwork has separate conditions.\n{original}"),
            original.replacen("Copyright", "COPYRIGHT", 1),
            original.replacen("\n", "\r\n", 1),
        ] {
            item.license_text = wrapped("ofl/example/OFL.txt", &text);
            assert_ne!(
                assess(&face(), &[item.clone()], &[]).status,
                LicenseStatus::VerifiedOpen
            );
        }
        item.license_text = format!(
            "{}\n{}",
            wrapped("ofl/example/OFL.txt", original),
            wrapped(
                "ofl/example/NOTICE",
                "Additional terms accompany this distribution."
            )
        );
        assert_ne!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
    }

    #[test]
    fn curated_additional_permission_is_preserved_and_not_generalized() {
        let original = include_str!("../tests/fixtures/lxgw-wenkai-OFL.txt");
        let mut item = evidence();
        item.license_text = wrapped("ofl/example/OFL.txt", original);
        let assessment = assess(&face(), &[item.clone()], &[]);
        assert_eq!(assessment.status, LicenseStatus::VerifiedOpen);
        assert!(
            assessment
                .conditions
                .iter()
                .any(|text| text.contains("附加授权"))
        );
        for changed in [
            original.replacen("2021-2026", "2021-2027", 1),
            format!("{original}\nAdditional web terms apply to all users."),
        ] {
            item.license_text = wrapped("ofl/example/OFL.txt", &changed);
            assert_ne!(
                assess(&face(), &[item.clone()], &[]).status,
                LicenseStatus::VerifiedOpen
            );
        }
    }

    #[test]
    fn curated_source_han_trademark_notices_keep_the_complete_ofl() {
        for original in [
            include_str!("../tests/fixtures/source-han-sans-OFL.txt"),
            include_str!("../tests/fixtures/source-han-serif-OFL.txt"),
        ] {
            let mut item = evidence();
            item.license_text = wrapped("ofl/example/OFL.txt", original);
            assert_eq!(
                assess(&face(), &[item.clone()], &[]).status,
                LicenseStatus::VerifiedOpen
            );
            item.license_text = wrapped(
                "ofl/example/OFL.txt",
                &format!("{original}\nSeparate business rights must be purchased."),
            );
            assert_ne!(
                assess(&face(), &[item], &[]).status,
                LicenseStatus::VerifiedOpen
            );
        }
    }

    #[test]
    fn canonical_terms_require_the_complete_unchanged_text() {
        assert_eq!(complete_open_license(OFL_FIXTURE), Some(LicenseKind::OfL));
        assert_eq!(
            complete_open_license(APACHE_FIXTURE),
            Some(LicenseKind::Apache2)
        );
        assert_eq!(complete_open_license(UFL_FIXTURE), Some(LicenseKind::Ufl));
        assert_eq!(
            complete_open_license("SIL OPEN FONT LICENSE Version 1.1"),
            None
        );
        assert_eq!(
            complete_open_license(
                &OFL_FIXTURE.replace("Neither the Font Software", "The Font Software")
            ),
            None
        );
        assert_eq!(
            complete_open_license(&OFL_FIXTURE.replace("DISCLAIMER", "")),
            None
        );
        assert_eq!(
            complete_open_license(&format!("{OFL_FIXTURE}\nPersonal use only")),
            None
        );
    }

    #[test]
    fn only_exact_official_evidence_verifies() {
        assert_eq!(
            assess(&face(), &[evidence()], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        let mut wrong_hash = evidence();
        wrong_hash.sha256 = "b".repeat(64);
        assert_ne!(
            assess(&face(), &[wrong_hash], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        let mut partial = evidence();
        partial.license_text = wrapped("ofl/example/OFL.txt", "SIL OPEN FONT LICENSE Version 1.1");
        assert_eq!(
            assess(&face(), &[partial], &[]).status,
            LicenseStatus::Unknown
        );
        let mut font = face();
        font.license_text = Some(OFL_FIXTURE.into());
        assert_eq!(assess(&font, &[], &[]).status, LicenseStatus::InferredOpen);
        let result = assess(&face(), &[], &[catalog()]);
        assert_eq!(result.status, LicenseStatus::InferredOpen);
        assert!(
            result
                .reasons
                .iter()
                .any(|reason| reason.contains("当前版本"))
        );
    }

    #[test]
    fn forged_or_unpinned_provenance_cannot_verify() {
        let original = evidence();
        for url in [
            original
                .source_url
                .replace("github.com", "github.com.attacker.example"),
            original
                .source_url
                .replace("google/fonts", "attacker/fonts"),
            original.source_url.replace("https://", "https://attacker@"),
            original.source_url.replace(&original.revision, "main"),
            format!("{}?download=1", original.source_url),
            original
                .source_url
                .replace("/ofl/example", "/ofl/%2e%2e/example"),
        ] {
            let mut item = original.clone();
            item.source_url = url;
            assert_ne!(
                assess(&face(), &[item], &[]).status,
                LicenseStatus::VerifiedOpen
            );
        }
        let mut item = original.clone();
        item.download_url = item.download_url.replace("/ofl/example/", "/ofl/other/");
        assert_ne!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        let mut item = original;
        item.revision = "b2".repeat(20);
        assert_ne!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
    }

    fn wrapped(path: &str, text: &str) -> String {
        let revision = "a1".repeat(20);
        format!(
            "\n===== {path} =====\nOfficial URL: https://raw.githubusercontent.com/google/fonts/{revision}/{path}\nRevision: {revision}\n\n{text}\n"
        )
    }

    #[test]
    fn copyright_reservation_and_document_wrappers_keep_open_terms_recognizable() {
        let mut item = evidence();
        item.license_text = wrapped("ofl/example/OFL.txt", OFL_FIXTURE);
        assert_eq!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        let text = format!(
            "Copyright 2026 The ABeeZee Project Authors. All rights reserved.\n{OFL_FIXTURE}"
        );
        assert_eq!(complete_open_license(&text), Some(LicenseKind::OfL));
        let original = OFL_FIXTURE.split_once("This Font Software").unwrap().1;
        let adobe = format!(
            "Copyright 2014-2025 Adobe (http://www.adobe.com/), with Reserved Font\nName 'Source'. Source is a trademark of Adobe in the United States\nand/or other countries.\nThis Font Software{original}"
        );
        assert_eq!(complete_open_license(&adobe), Some(LicenseKind::OfL));
        let abel = format!(
            "Copyright (c) 2011, Matthew Desmond (http://www.madtype.com | mattdesmond@gmail.com),with Reserved Font Name Abel.\nThis Font Software{original}"
        );
        assert_eq!(complete_open_license(&abel), Some(LicenseKind::OfL));
    }

    #[test]
    fn known_restrictions_normalize_whitespace_punctuation_and_unicode_spaces() {
        for restriction in [
            "ADDITIONAL TERMS: NOT FOR\nCOMMERCIAL USE.",
            "Not\u{a0}for\u{a0}commercial\u{a0}use.",
            "Not-for-commercial-use.",
            "Personal\nuse only",
            "禁止\n商用",
        ] {
            let mut item = evidence();
            item.license_text = wrapped(
                "ofl/example/OFL.txt",
                &format!("{OFL_FIXTURE}\n{restriction}"),
            );
            assert_eq!(
                assess(&face(), &[item], &[]).status,
                LicenseStatus::Conflict,
                "{restriction}"
            );
        }
    }

    #[test]
    fn unknown_annexes_cannot_be_hidden_before_or_after_standard_terms() {
        for annex in [
            "Commercial use of this font requires a separately purchased licence.",
            "A separate agreement governs business projects.",
            "ADDITIONAL PERMISSION: fonts can be shared on non-commercial platforms.",
            "Attribution notice.",
        ] {
            for text in [
                format!("{annex}\n{OFL_FIXTURE}"),
                format!("{OFL_FIXTURE}\n{annex}"),
            ] {
                let mut item = evidence();
                item.license_text = wrapped("ofl/example/OFL.txt", &text);
                assert_eq!(
                    assess(&face(), &[item], &[catalog()]).status,
                    LicenseStatus::Unknown,
                    "{annex}"
                );
            }
        }
    }

    #[test]
    fn copyright_fields_cannot_swallow_free_form_terms() {
        for prefix in [
            "Copyright 2026 Example. Commercial projects require a separate agreement.",
            "Copyright 2026 Nonprofit Deployments Exclusively.",
            "Copyright 2026 The Unknown Project Authors",
            "Copyright 2026 Adobe Additional Rules",
            "Copyright 2026 Commercial-Use-Prohibited",
            "Copyright 2026 No-Redistribution-Allowed",
            "Copyright 2026 Not-For-Resale",
            "Copyright 2026 The Commercial-Use-Prohibited Project Authors",
            "Copyright 2026 The No-Redistribution-Allowed Project Authors",
            "Copyright 2026 The Not-For-Resale Project Authors",
            "Copyright 2026 Example [ADDITIONAL PERMISSION] Any terms follow.",
            "Copyright 2026 Example, with Reserved Font Name '\''.",
        ] {
            let mut item = evidence();
            item.license_text = wrapped("ofl/example/OFL.txt", &format!("{prefix}\n{OFL_FIXTURE}"));
            assert_eq!(assess(&face(), &[item], &[]).status, LicenseStatus::Unknown);
        }
    }

    #[test]
    fn multiple_full_licenses_conflict_in_plain_and_wrapped_documents() {
        for text in [
            wrapped(
                "ofl/example/OFL.txt",
                &format!("{OFL_FIXTURE}\n{APACHE_FIXTURE}"),
            ),
            format!(
                "{}{}",
                wrapped("ofl/example/OFL.txt", OFL_FIXTURE),
                wrapped("ofl/example/LICENSE", APACHE_FIXTURE)
            ),
        ] {
            let mut item = evidence();
            item.license_text = text;
            assert_eq!(
                assess(&face(), &[item], &[]).status,
                LicenseStatus::Conflict
            );
        }
        let mut item = evidence();
        item.license_kind = LicenseKind::Ufl;
        item.license_text = format!(
            "{}{}",
            wrapped("ofl/example/LICENCE.txt", UFL_FIXTURE),
            wrapped("ofl/example/UFL.txt", UFL_FIXTURE)
        );
        assert_eq!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
    }

    #[test]
    fn every_wrapped_document_and_its_provenance_must_be_understood() {
        let valid = wrapped("ofl/example/OFL.txt", OFL_FIXTURE);
        let revision = evidence().revision;
        for text in [
            format!(
                "{valid}{}",
                wrapped("ofl/example/NOTICE", "Attribution notice.")
            ),
            format!(
                "{valid}{}",
                wrapped(
                    "ofl/example/NOTICE",
                    "Business projects require a separate agreement."
                )
            ),
            format!("{valid}{valid}"),
            valid.replace(
                &format!("Revision: {revision}"),
                &format!("Revision: {}", "b2".repeat(20)),
            ),
            valid.replace(
                "raw.githubusercontent.com/google/fonts/",
                "raw.githubusercontent.com/attacker/fonts/",
            ),
            valid.replace("===== ofl/example/OFL.txt", "===== ofl/other/OFL.txt"),
            valid.replace(
                "/ofl/example/OFL.txt\nRevision:",
                "/ofl/other/OFL.txt\nRevision:",
            ),
            valid.replace("\n\nCopyright", "\nCopyright"),
            format!("Arbitrary introduction\n{valid}"),
            format!("{valid}Unparsed residual prose"),
        ] {
            let mut item = evidence();
            item.license_text = text;
            assert_eq!(assess(&face(), &[item], &[]).status, LicenseStatus::Unknown);
        }
        let mut item = evidence();
        item.license_text = format!(
            "{valid}{}",
            wrapped("ofl/example/NOTICE", "NOT FOR\nCOMMERCIAL USE")
        );
        assert_eq!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::Conflict
        );
    }

    #[test]
    fn bare_or_additional_unrecognized_records_cannot_verify() {
        for text in [OFL_FIXTURE, "No permission is granted for resale."] {
            let mut bare = evidence();
            bare.license_text = text.into();
            assert_eq!(
                assess(&face(), &[bare.clone()], &[]).status,
                LicenseStatus::Unknown
            );
            for entries in [[evidence(), bare.clone()], [bare.clone(), evidence()]] {
                assert_eq!(
                    assess(&face(), &entries, &[]).status,
                    LicenseStatus::Unknown
                );
            }
        }
    }

    #[test]
    fn document_directory_policy_matches_each_official_source() {
        let mut item = evidence();
        item.license_text = wrapped("OFL.txt", OFL_FIXTURE);
        assert_eq!(
            assess(&face(), &[item.clone()], &[]).status,
            LicenseStatus::Unknown
        );
        item.source_url = item
            .source_url
            .replace("google/fonts", "adobe-fonts/source-han-sans")
            .replace("ofl/example", "OTC");
        item.download_url = item
            .download_url
            .replace("google/fonts", "adobe-fonts/source-han-sans")
            .replace("ofl/example", "OTC");
        item.license_text = item
            .license_text
            .replace("google/fonts", "adobe-fonts/source-han-sans");
        assert_eq!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::VerifiedOpen
        );
    }

    #[test]
    fn standard_terms_may_not_be_assembled_across_documents() {
        let middle = OFL_FIXTURE.find("DEFINITIONS").unwrap();
        let mut item = evidence();
        item.license_text = format!(
            "{}{}",
            wrapped("ofl/example/OFL.txt", &OFL_FIXTURE[..middle]),
            wrapped("ofl/example/LICENSE", &OFL_FIXTURE[middle..])
        );
        assert_eq!(assess(&face(), &[item], &[]).status, LicenseStatus::Unknown);
    }

    #[test]
    fn unknown_terms_in_other_matching_evidence_block_verification_in_either_order() {
        let mut uncertain = evidence();
        uncertain.license_text = wrapped(
            "ofl/example/OFL.txt",
            &format!("{OFL_FIXTURE}\nBusiness projects require a separate agreement."),
        );
        for items in [
            [evidence(), uncertain.clone()],
            [uncertain.clone(), evidence()],
        ] {
            assert_eq!(assess(&face(), &items, &[]).status, LicenseStatus::Unknown);
        }
    }

    #[test]
    fn embedded_unknown_annex_cannot_be_overridden_by_clean_evidence() {
        let mut font = face();
        font.license_text = Some(format!(
            "{OFL_FIXTURE}\nBusiness projects require a separate agreement."
        ));
        assert_eq!(
            assess(&font, &[evidence()], &[]).status,
            LicenseStatus::Unknown
        );
        font.license_text = Some(format!(
            "Copyright 2026 The ABeeZee Project Authors. All rights reserved.\n{OFL_FIXTURE}"
        ));
        assert_eq!(
            assess(&font, &[evidence()], &[]).status,
            LicenseStatus::VerifiedOpen
        );
    }

    #[test]
    fn punctuation_and_non_ascii_content_inside_terms_remain_significant() {
        for text in [
            OFL_FIXTURE.replace(
                "Permission is hereby granted",
                "Permission is hereby granted 附加约定",
            ),
            OFL_FIXTURE.replace(
                "subject to the following conditions:",
                "subject to the following conditions!",
            ),
        ] {
            let mut item = evidence();
            item.license_text = wrapped("ofl/example/OFL.txt", &text);
            assert_eq!(assess(&face(), &[item], &[]).status, LicenseStatus::Unknown);
        }
    }

    #[test]
    fn conflicting_labels_and_metadata_are_explained() {
        let mut item = evidence();
        item.license_kind = LicenseKind::Apache2;
        assert_eq!(
            assess(&face(), &[item], &[]).status,
            LicenseStatus::Conflict
        );
        let mut font = face();
        font.license_text = Some("Personal use only".into());
        assert_eq!(
            assess(&font, &[evidence()], &[]).status,
            LicenseStatus::Conflict
        );
        let mut second = evidence();
        second.license_kind = LicenseKind::Apache2;
        second.license_text = wrapped("ofl/example/LICENSE", APACHE_FIXTURE);
        let result = assess(&face(), &[evidence(), second], &[]);
        assert_eq!(result.status, LicenseStatus::Conflict);
        assert!(
            result
                .reasons
                .iter()
                .any(|reason| reason.contains("同一文件指纹"))
        );
    }

    #[test]
    fn contradictory_partial_evidence_is_conservative_in_either_order() {
        let mut open = evidence();
        open.license_text = wrapped("ofl/example/OFL.txt", "SIL OPEN FONT LICENSE Version 1.1");
        let mut proprietary = evidence();
        proprietary.license_kind = LicenseKind::Proprietary;
        proprietary.license_text = wrapped("ofl/example/LICENSE", "Personal use only");
        for entries in [
            [open.clone(), proprietary.clone()],
            [proprietary.clone(), open.clone()],
        ] {
            assert_eq!(
                assess(&face(), &entries, &[]).status,
                LicenseStatus::Conflict
            );
        }
        let mut unknown = evidence();
        unknown.license_kind = LicenseKind::Unknown;
        unknown.license_text = String::new();
        assert_eq!(
            assess(&face(), &[proprietary, unknown], &[]).status,
            LicenseStatus::NeedsEntitlement
        );
    }

    #[test]
    fn embedding_flags_and_missing_information_do_not_establish_usage_rights() {
        let mut font = face();
        font.embedding_flags = Some(0x0102);
        assert_eq!(assess(&font, &[], &[]).status, LicenseStatus::Unknown);
        assert_eq!(
            assess(&font, &[evidence()], &[]).status,
            LicenseStatus::VerifiedOpen
        );
        font.license_text = Some("Proprietary commercial license".into());
        assert_eq!(
            assess(&font, &[], &[]).status,
            LicenseStatus::NeedsEntitlement
        );
        let result = assess(&face(), &[], &[]);
        assert!(
            result
                .reasons
                .iter()
                .any(|reason| reason.contains("不等于禁止"))
        );
    }

    const OFL_FIXTURE: &str = "Copyright 2011 The ABeeZee Project Authors (https://github.com/googlefonts/abeezee), with Reserved Font Name 'ABeeZee'\r\n\r\nThis Font Software is licensed under the SIL Open Font License, Version 1.1.\r\nThis license is copied below, and is also available with a FAQ at:\r\nhttps://scripts.sil.org/OFL\r\n\r\n\r\n-----------------------------------------------------------\r\nSIL OPEN FONT LICENSE Version 1.1 - 26 February 2007\r\n-----------------------------------------------------------\r\n\r\nPREAMBLE\r\nThe goals of the Open Font License (OFL) are to stimulate worldwide\r\ndevelopment of collaborative font projects, to support the font creation\r\nefforts of academic and linguistic communities, and to provide a free and\r\nopen framework in which fonts may be shared and improved in partnership\r\nwith others.\r\n\r\nThe OFL allows the licensed fonts to be used, studied, modified and\r\nredistributed freely as long as they are not sold by themselves. The\r\nfonts, including any derivative works, can be bundled, embedded, \r\nredistributed and/or sold with any software provided that any reserved\r\nnames are not used by derivative works. The fonts and derivatives,\r\nhowever, cannot be released under any other type of license. The\r\nrequirement for fonts to remain under this license does not apply\r\nto any document created using the fonts or their derivatives.\r\n\r\nDEFINITIONS\r\n\"Font Software\" refers to the set of files released by the Copyright\r\nHolder(s) under this license and clearly marked as such. This may\r\ninclude source files, build scripts and documentation.\r\n\r\n\"Reserved Font Name\" refers to any names specified as such after the\r\ncopyright statement(s).\r\n\r\n\"Original Version\" refers to the collection of Font Software components as\r\ndistributed by the Copyright Holder(s).\r\n\r\n\"Modified Version\" refers to any derivative made by adding to, deleting,\r\nor substituting -- in part or in whole -- any of the components of the\r\nOriginal Version, by changing formats or by porting the Font Software to a\r\nnew environment.\r\n\r\n\"Author\" refers to any designer, engineer, programmer, technical\r\nwriter or other person who contributed to the Font Software.\r\n\r\nPERMISSION & CONDITIONS\r\nPermission is hereby granted, free of charge, to any person obtaining\r\na copy of the Font Software, to use, study, copy, merge, embed, modify,\r\nredistribute, and sell modified and unmodified copies of the Font\r\nSoftware, subject to the following conditions:\r\n\r\n1) Neither the Font Software nor any of its individual components,\r\nin Original or Modified Versions, may be sold by itself.\r\n\r\n2) Original or Modified Versions of the Font Software may be bundled,\r\nredistributed and/or sold with any software, provided that each copy\r\ncontains the above copyright notice and this license. These can be\r\nincluded either as stand-alone text files, human-readable headers or\r\nin the appropriate machine-readable metadata fields within text or\r\nbinary files as long as those fields can be easily viewed by the user.\r\n\r\n3) No Modified Version of the Font Software may use the Reserved Font\r\nName(s) unless explicit written permission is granted by the corresponding\r\nCopyright Holder. This restriction only applies to the primary font name as\r\npresented to the users.\r\n\r\n4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font\r\nSoftware shall not be used to promote, endorse or advertise any\r\nModified Version, except to acknowledge the contribution(s) of the\r\nCopyright Holder(s) and the Author(s) or with their explicit written\r\npermission.\r\n\r\n5) The Font Software, modified or unmodified, in part or in whole,\r\nmust be distributed entirely under this license, and must not be\r\ndistributed under any other license. The requirement for fonts to\r\nremain under this license does not apply to any document created\r\nusing the Font Software.\r\n\r\nTERMINATION\r\nThis license becomes null and void if any of the above conditions are\r\nnot met.\r\n\r\nDISCLAIMER\r\nTHE FONT SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND,\r\nEXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF\r\nMERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT\r\nOF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE\r\nCOPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,\r\nINCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL\r\nDAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING\r\nFROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM\r\nOTHER DEALINGS IN THE FONT SOFTWARE.\r\n";

    #[cfg(test)]
    const APACHE_FIXTURE: &str = "\n                                 Apache License\n                           Version 2.0, January 2004\n                        http://www.apache.org/licenses/\n\n   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION\n\n   1. Definitions.\n\n      \"License\" shall mean the terms and conditions for use, reproduction,\n      and distribution as defined by Sections 1 through 9 of this document.\n\n      \"Licensor\" shall mean the copyright owner or entity authorized by\n      the copyright owner that is granting the License.\n\n      \"Legal Entity\" shall mean the union of the acting entity and all\n      other entities that control, are controlled by, or are under common\n      control with that entity. For the purposes of this definition,\n      \"control\" means (i) the power, direct or indirect, to cause the\n      direction or management of such entity, whether by contract or\n      otherwise, or (ii) ownership of fifty percent (50%) or more of the\n      outstanding shares, or (iii) beneficial ownership of such entity.\n\n      \"You\" (or \"Your\") shall mean an individual or Legal Entity\n      exercising permissions granted by this License.\n\n      \"Source\" form shall mean the preferred form for making modifications,\n      including but not limited to software source code, documentation\n      source, and configuration files.\n\n      \"Object\" form shall mean any form resulting from mechanical\n      transformation or translation of a Source form, including but\n      not limited to compiled object code, generated documentation,\n      and conversions to other media types.\n\n      \"Work\" shall mean the work of authorship, whether in Source or\n      Object form, made available under the License, as indicated by a\n      copyright notice that is included in or attached to the work\n      (an example is provided in the Appendix below).\n\n      \"Derivative Works\" shall mean any work, whether in Source or Object\n      form, that is based on (or derived from) the Work and for which the\n      editorial revisions, annotations, elaborations, or other modifications\n      represent, as a whole, an original work of authorship. For the purposes\n      of this License, Derivative Works shall not include works that remain\n      separable from, or merely link (or bind by name) to the interfaces of,\n      the Work and Derivative Works thereof.\n\n      \"Contribution\" shall mean any work of authorship, including\n      the original version of the Work and any modifications or additions\n      to that Work or Derivative Works thereof, that is intentionally\n      submitted to Licensor for inclusion in the Work by the copyright owner\n      or by an individual or Legal Entity authorized to submit on behalf of\n      the copyright owner. For the purposes of this definition, \"submitted\"\n      means any form of electronic, verbal, or written communication sent\n      to the Licensor or its representatives, including but not limited to\n      communication on electronic mailing lists, source code control systems,\n      and issue tracking systems that are managed by, or on behalf of, the\n      Licensor for the purpose of discussing and improving the Work, but\n      excluding communication that is conspicuously marked or otherwise\n      designated in writing by the copyright owner as \"Not a Contribution.\"\n\n      \"Contributor\" shall mean Licensor and any individual or Legal Entity\n      on behalf of whom a Contribution has been received by Licensor and\n      subsequently incorporated within the Work.\n\n   2. Grant of Copyright License. Subject to the terms and conditions of\n      this License, each Contributor hereby grants to You a perpetual,\n      worldwide, non-exclusive, no-charge, royalty-free, irrevocable\n      copyright license to reproduce, prepare Derivative Works of,\n      publicly display, publicly perform, sublicense, and distribute the\n      Work and such Derivative Works in Source or Object form.\n\n   3. Grant of Patent License. Subject to the terms and conditions of\n      this License, each Contributor hereby grants to You a perpetual,\n      worldwide, non-exclusive, no-charge, royalty-free, irrevocable\n      (except as stated in this section) patent license to make, have made,\n      use, offer to sell, sell, import, and otherwise transfer the Work,\n      where such license applies only to those patent claims licensable\n      by such Contributor that are necessarily infringed by their\n      Contribution(s) alone or by combination of their Contribution(s)\n      with the Work to which such Contribution(s) was submitted. If You\n      institute patent litigation against any entity (including a\n      cross-claim or counterclaim in a lawsuit) alleging that the Work\n      or a Contribution incorporated within the Work constitutes direct\n      or contributory patent infringement, then any patent licenses\n      granted to You under this License for that Work shall terminate\n      as of the date such litigation is filed.\n\n   4. Redistribution. You may reproduce and distribute copies of the\n      Work or Derivative Works thereof in any medium, with or without\n      modifications, and in Source or Object form, provided that You\n      meet the following conditions:\n\n      (a) You must give any other recipients of the Work or\n          Derivative Works a copy of this License; and\n\n      (b) You must cause any modified files to carry prominent notices\n          stating that You changed the files; and\n\n      (c) You must retain, in the Source form of any Derivative Works\n          that You distribute, all copyright, patent, trademark, and\n          attribution notices from the Source form of the Work,\n          excluding those notices that do not pertain to any part of\n          the Derivative Works; and\n\n      (d) If the Work includes a \"NOTICE\" text file as part of its\n          distribution, then any Derivative Works that You distribute must\n          include a readable copy of the attribution notices contained\n          within such NOTICE file, excluding those notices that do not\n          pertain to any part of the Derivative Works, in at least one\n          of the following places: within a NOTICE text file distributed\n          as part of the Derivative Works; within the Source form or\n          documentation, if provided along with the Derivative Works; or,\n          within a display generated by the Derivative Works, if and\n          wherever such third-party notices normally appear. The contents\n          of the NOTICE file are for informational purposes only and\n          do not modify the License. You may add Your own attribution\n          notices within Derivative Works that You distribute, alongside\n          or as an addendum to the NOTICE text from the Work, provided\n          that such additional attribution notices cannot be construed\n          as modifying the License.\n\n      You may add Your own copyright statement to Your modifications and\n      may provide additional or different license terms and conditions\n      for use, reproduction, or distribution of Your modifications, or\n      for any such Derivative Works as a whole, provided Your use,\n      reproduction, and distribution of the Work otherwise complies with\n      the conditions stated in this License.\n\n   5. Submission of Contributions. Unless You explicitly state otherwise,\n      any Contribution intentionally submitted for inclusion in the Work\n      by You to the Licensor shall be under the terms and conditions of\n      this License, without any additional terms or conditions.\n      Notwithstanding the above, nothing herein shall supersede or modify\n      the terms of any separate license agreement you may have executed\n      with Licensor regarding such Contributions.\n\n   6. Trademarks. This License does not grant permission to use the trade\n      names, trademarks, service marks, or product names of the Licensor,\n      except as required for reasonable and customary use in describing the\n      origin of the Work and reproducing the content of the NOTICE file.\n\n   7. Disclaimer of Warranty. Unless required by applicable law or\n      agreed to in writing, Licensor provides the Work (and each\n      Contributor provides its Contributions) on an \"AS IS\" BASIS,\n      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or\n      implied, including, without limitation, any warranties or conditions\n      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A\n      PARTICULAR PURPOSE. You are solely responsible for determining the\n      appropriateness of using or redistributing the Work and assume any\n      risks associated with Your exercise of permissions under this License.\n\n   8. Limitation of Liability. In no event and under no legal theory,\n      whether in tort (including negligence), contract, or otherwise,\n      unless required by applicable law (such as deliberate and grossly\n      negligent acts) or agreed to in writing, shall any Contributor be\n      liable to You for damages, including any direct, indirect, special,\n      incidental, or consequential damages of any character arising as a\n      result of this License or out of the use or inability to use the\n      Work (including but not limited to damages for loss of goodwill,\n      work stoppage, computer failure or malfunction, or any and all\n      other commercial damages or losses), even if such Contributor\n      has been advised of the possibility of such damages.\n\n   9. Accepting Warranty or Additional Liability. While redistributing\n      the Work or Derivative Works thereof, You may choose to offer,\n      and charge a fee for, acceptance of support, warranty, indemnity,\n      or other liability obligations and/or rights consistent with this\n      License. However, in accepting such obligations, You may act only\n      on Your own behalf and on Your sole responsibility, not on behalf\n      of any other Contributor, and only if You agree to indemnify,\n      defend, and hold each Contributor harmless for any liability\n      incurred by, or claims asserted against, such Contributor by reason\n      of your accepting any such warranty or additional liability.\n\n   END OF TERMS AND CONDITIONS\n\n   APPENDIX: How to apply the Apache License to your work.\n\n      To apply the Apache License to your work, attach the following\n      boilerplate notice, with the fields enclosed by brackets \"[]\"\n      replaced with your own identifying information. (Don't include\n      the brackets!)  The text should be enclosed in the appropriate\n      comment syntax for the file format. We also recommend that a\n      file or class name and description of purpose be included on the\n      same \"printed page\" as the copyright notice for easier\n      identification within third-party archives.\n\n   Copyright [yyyy] [name of copyright owner]\n\n   Licensed under the Apache License, Version 2.0 (the \"License\");\n   you may not use this file except in compliance with the License.\n   You may obtain a copy of the License at\n\n       http://www.apache.org/licenses/LICENSE-2.0\n\n   Unless required by applicable law or agreed to in writing, software\n   distributed under the License is distributed on an \"AS IS\" BASIS,\n   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.\n   See the License for the specific language governing permissions and\n   limitations under the License.\n";

    #[cfg(test)]
    const UFL_FIXTURE: &str = "-------------------------------\nUBUNTU FONT LICENCE Version 1.0\n-------------------------------\n\nPREAMBLE\nThis licence allows the licensed fonts to be used, studied, modified and\nredistributed freely. The fonts, including any derivative works, can be\nbundled, embedded, and redistributed provided the terms of this licence\nare met. The fonts and derivatives, however, cannot be released under\nany other licence. The requirement for fonts to remain under this\nlicence does not require any document created using the fonts or their\nderivatives to be published under this licence, as long as the primary\npurpose of the document is not to be a vehicle for the distribution of\nthe fonts.\n\nDEFINITIONS\n\"Font Software\" refers to the set of files released by the Copyright\nHolder(s) under this licence and clearly marked as such. This may\ninclude source files, build scripts and documentation.\n\n\"Original Version\" refers to the collection of Font Software components\nas received under this licence.\n\n\"Modified Version\" refers to any derivative made by adding to, deleting,\nor substituting -- in part or in whole -- any of the components of the\nOriginal Version, by changing formats or by porting the Font Software to\na new environment.\n\n\"Copyright Holder(s)\" refers to all individuals and companies who have a\ncopyright ownership of the Font Software.\n\n\"Substantially Changed\" refers to Modified Versions which can be easily\nidentified as dissimilar to the Font Software by users of the Font\nSoftware comparing the Original Version with the Modified Version.\n\nTo \"Propagate\" a work means to do anything with it that, without\npermission, would make you directly or secondarily liable for\ninfringement under applicable copyright law, except executing it on a\ncomputer or modifying a private copy. Propagation includes copying,\ndistribution (with or without modification and with or without charging\na redistribution fee), making available to the public, and in some\ncountries other activities as well.\n\nPERMISSION & CONDITIONS\nThis licence does not grant any rights under trademark law and all such\nrights are reserved.\n\nPermission is hereby granted, free of charge, to any person obtaining a\ncopy of the Font Software, to propagate the Font Software, subject to\nthe below conditions:\n\n1) Each copy of the Font Software must contain the above copyright\nnotice and this licence. These can be included either as stand-alone\ntext files, human-readable headers or in the appropriate machine-\nreadable metadata fields within text or binary files as long as those\nfields can be easily viewed by the user.\n\n2) The font name complies with the following:\n(a) The Original Version must retain its name, unmodified.\n(b) Modified Versions which are Substantially Changed must be renamed to\navoid use of the name of the Original Version or similar names entirely.\n(c) Modified Versions which are not Substantially Changed must be\nrenamed to both (i) retain the name of the Original Version and (ii) add\nadditional naming elements to distinguish the Modified Version from the\nOriginal Version. The name of such Modified Versions must be the name of\nthe Original Version, with \"derivative X\" where X represents the name of\nthe new work, appended to that name.\n\n3) The name(s) of the Copyright Holder(s) and any contributor to the\nFont Software shall not be used to promote, endorse or advertise any\nModified Version, except (i) as required by this licence, (ii) to\nacknowledge the contribution(s) of the Copyright Holder(s) or (iii) with\ntheir explicit written permission.\n\n4) The Font Software, modified or unmodified, in part or in whole, must\nbe distributed entirely under this licence, and must not be distributed\nunder any other licence. The requirement for fonts to remain under this\nlicence does not affect any document created using the Font Software,\nexcept any version of the Font Software extracted from a document\ncreated using the Font Software may only be distributed under this\nlicence.\n\nTERMINATION\nThis licence becomes null and void if any of the above conditions are\nnot met.\n\nDISCLAIMER\nTHE FONT SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND,\nEXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF\nMERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF\nCOPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE\nCOPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,\nINCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL\nDAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING\nFROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM OTHER\nDEALINGS IN THE FONT SOFTWARE.\n";
}
