use anyhow::{Context, Result, bail, ensure};
use url::Url;

pub(crate) const REPOSITORIES: &[&str] = &[
    "google/fonts",
    "notofonts/noto-cjk",
    "adobe-fonts/source-han-sans",
    "adobe-fonts/source-han-serif",
    "lxgw/LxgwWenKai",
];

pub(crate) fn is_revision(revision: &str) -> bool {
    revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Repository paths are relative POSIX paths, independent of the host OS.
pub(crate) fn validate_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && path.len() <= 1024,
        "invalid repository path length"
    );
    ensure!(
        !path.contains(['\\', ':', '%', '?', '#']) && !path.chars().any(char::is_control),
        "unsafe repository path"
    );
    for segment in path.split('/') {
        ensure!(
            !segment.is_empty() && segment != "." && segment != "..",
            "repository path traversal"
        );
        ensure!(!segment.ends_with(['.', ' ']), "unsafe Windows path suffix");
        ensure!(
            !segment.contains(['<', '>', '"', '|', '*']),
            "unsafe Windows filename"
        );
        let stem = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        ensure!(
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit()),
            "reserved Windows filename"
        );
    }
    Ok(())
}

fn base_url(value: &str) -> Result<Url> {
    ensure!(
        !value.contains('\\') && !value.chars().any(char::is_control),
        "unsafe URL spelling"
    );
    let lower = value.to_ascii_lowercase();
    ensure!(
        !["%2e", "%2f", "%5c", "%00", "%3a", "/../", "/./"]
            .iter()
            .any(|s| lower.contains(s))
            && !lower.ends_with("/..")
            && !lower.ends_with("/."),
        "URL traversal or encoded separator refused"
    );
    let url = Url::parse(value).context("invalid official URL")?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none_or(|p| p == 443)
            && url.fragment().is_none(),
        "official URL requires HTTPS without credentials, alternate ports or fragment"
    );
    Ok(url)
}

pub(crate) fn raw_url(repository: &str, revision: &str, path: &str) -> Result<Url> {
    ensure!(
        REPOSITORIES.contains(&repository) && is_revision(revision),
        "untrusted repository or mutable revision"
    );
    validate_path(path)?;
    // Match RFC 3986 encoding used by the bundled builder, including variable
    // font brackets. Url::path_segments_mut leaves literal brackets untouched.
    let mut encoded = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok(Url::parse(&format!(
        "https://raw.githubusercontent.com/{repository}/{revision}/{encoded}"
    ))?)
}

pub(crate) fn validate_raw(
    value: &str,
    repository: &str,
    revision: &str,
    path: &str,
) -> Result<Url> {
    let url = base_url(value)?;
    ensure!(
        url.host_str() == Some("raw.githubusercontent.com") && url.query().is_none(),
        "untrusted font download host or query"
    );
    let expected = raw_url(repository, revision, path)?;
    ensure!(
        url == expected,
        "font URL is not bound to this repository, revision and path: {url}, expected {expected}"
    );
    Ok(url)
}

pub(crate) fn source_url(repository: &str, revision: &str, directory: &str) -> Result<Url> {
    ensure!(
        REPOSITORIES.contains(&repository) && is_revision(revision),
        "untrusted repository or mutable revision"
    );
    if !directory.is_empty() {
        validate_path(directory)?;
    }
    let mut url = Url::parse("https://github.com/")?;
    {
        let mut parts = url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid URL base"))?;
        parts
            .extend(repository.split('/'))
            .push("tree")
            .push(revision);
        if !directory.is_empty() {
            parts.extend(directory.split('/'));
        }
    }
    Ok(url)
}

pub(crate) fn parse_source(value: &str, revision: &str) -> Result<(String, String)> {
    let url = base_url(value)?;
    ensure!(
        url.host_str() == Some("github.com") && url.query().is_none(),
        "untrusted source page"
    );
    let parts: Vec<_> = url
        .path_segments()
        .context("missing source path")?
        .collect();
    ensure!(
        parts.len() >= 4 && parts[2] == "tree" && parts[3] == revision && is_revision(revision),
        "source page is not pinned to the declared revision"
    );
    let repository = format!("{}/{}", parts[0], parts[1]);
    let encoded_directory = parts[4..].join("/");
    // Catalog source directories are ASCII upstream directory identifiers.
    ensure!(
        !encoded_directory.contains('%'),
        "encoded source directory is unsupported"
    );
    let expected = source_url(&repository, revision, &encoded_directory)?;
    ensure!(url == expected, "non-canonical source page");
    Ok((repository, encoded_directory))
}

pub(crate) fn validate_request_url(value: &str) -> Result<Url> {
    let url = base_url(value)?;
    match url.host_str() {
        Some("fonts.google.com") if url.path() == "/metadata/fonts" && url.query().is_none() => {
            Ok(url)
        }
        Some("api.github.com") => {
            let parts: Vec<_> = url.path_segments().context("missing API path")?.collect();
            ensure!(
                parts.len() >= 5 && parts[0] == "repos",
                "unsupported official API path"
            );
            let repository = format!("{}/{}", parts[1], parts[2]);
            ensure!(
                REPOSITORIES.contains(&repository.as_str()),
                "untrusted API repository"
            );
            let head = parts.len() == 5
                && parts[3] == "commits"
                && matches!(parts[4], "main" | "master")
                && url.query().is_none();
            let tree = parts.len() == 6
                && parts[3] == "git"
                && parts[4] == "trees"
                && is_revision(parts[5])
                && url.query() == Some("recursive=1");
            ensure!(head || tree, "unsupported official API endpoint");
            Ok(url)
        }
        Some("raw.githubusercontent.com") => {
            let parts: Vec<_> = url.path_segments().context("missing raw path")?.collect();
            ensure!(parts.len() >= 4 && url.query().is_none(), "invalid raw URL");
            let repository = format!("{}/{}", parts[0], parts[1]);
            ensure!(
                REPOSITORIES.contains(&repository.as_str()) && is_revision(parts[2]),
                "untrusted raw repository or mutable revision"
            );
            // Exact file binding is checked by validate_raw before this transport check.
            Ok(url)
        }
        _ => bail!("untrusted official endpoint"),
    }
}

pub(crate) fn is_license_file(path: &str) -> bool {
    let name = path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(
        name.as_str(),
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
    ) || name.starts_with("LICENSE-")
}

pub(crate) fn is_font_file(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "ttf" | "otf" | "ttc" | "otc"
        )
    })
}

pub(crate) fn is_under(path: &str, directory: &str) -> bool {
    directory.is_empty()
        || path
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn license_applies(path: &str, directory: &str) -> bool {
    match path.rsplit_once('/') {
        None => true,
        Some((parent, _)) => parent == directory || is_under(directory, parent),
    }
}
