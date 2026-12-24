//! Project status badges are snapshots of changing values. Identify them by
//! source, never by dimensions, alt text, or the file extension alone.
use scraper::{Html, Node, Selector};
use url::Url;

pub(crate) const MARKER: &str = "pagehub-image:badge";

pub(crate) fn is_badge(source: &str) -> bool {
    let source = source.trim();
    let parsed = if source.starts_with("//") {
        Url::parse(&format!("https:{source}"))
    } else {
        Url::parse(source)
    };
    let Ok(url) = parsed else { return false };
    // GitHub Camo puts the hex-encoded original URL after the digest. Decode
    // only for classification. Never request the decoded URL or unwrap twice.
    if url.host_str() == Some("camo.githubusercontent.com") {
        return camo_source(&url).is_some_and(|original| badge_endpoint(&original));
    }
    badge_endpoint(&url)
}

fn camo_source(url: &Url) -> Option<Url> {
    let hex = url.path_segments()?.next_back()?;
    if hex.len() > 8192 || hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|n| u8::from_str_radix(&hex[n..n + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Url::parse(std::str::from_utf8(&bytes).ok()?).ok()
}

fn badge_endpoint(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let path = url.path();
    match url.host_str().unwrap_or_default() {
        "img.shields.io" | "badgen.net" | "flat.badgen.net" | "badge.fury.io"
        | "badges.gitter.im" => true,
        "shields.io" => path.starts_with("/badge/") || path.starts_with("/github/"),
        "github.com" => path.contains("/workflows/") && path.ends_with("/badge.svg"),
        "codecov.io" | "www.codecov.io" | "coveralls.io" => {
            path.ends_with("/badge.svg")
                || path.ends_with("/badge.png")
                || path.ends_with("/coverage.svg")
        }
        "travis-ci.org" | "travis-ci.com" | "app.travis-ci.com" => {
            path.matches('/').count() == 2 && (path.ends_with(".svg") || path.ends_with(".png"))
        }
        "circleci.com" => {
            (path.starts_with("/gh/") || path.starts_with("/bb/"))
                && (path.ends_with(".svg") || path.ends_with(".png"))
        }
        "ci.appveyor.com" => path.starts_with("/api/projects/status/"),
        "sonarcloud.io" => path.starts_with("/api/project_badges/"),
        "trendshift.io" => path.starts_with("/api/badge/"),
        "www.star-history.com" | "star-history.com" | "api.star-history.com" => path == "/badge",
        // GitLab, including self-hosted installations.
        _ => {
            path.contains("/badges/")
                && (path.ends_with("/pipeline.svg") || path.ends_with("/coverage.svg"))
        }
    }
}

// Both Markdown and HTML have already been sanitized and mapped to internal
// image URLs. Drop the entire badge, not just its src (which leaves alt text).
pub(crate) fn remove_from_reader(html: String) -> String {
    if !html.contains(MARKER) {
        return html;
    }
    let mut doc = Html::parse_fragment(&html);
    let selector = Selector::parse(&format!(r#"img[src="{MARKER}"]"#)).unwrap();
    let ids: Vec<_> = doc.select(&selector).map(|img| img.id()).collect();
    for id in ids {
        let mut target = doc.tree.get(id).unwrap();
        // Remove a wrapping link or badge-only line, but preserve any real
        // link text, neighboring illustrations and surrounding structure.
        while let Some(parent) = target.parent() {
            let Node::Element(el) = parent.value() else {
                break;
            };
            if !matches!(
                el.name(),
                "a" | "span" | "strong" | "em" | "p" | "div" | "picture"
            ) || !parent.children().all(|child| {
                child.id() == target.id()
                    || match child.value() {
                        Node::Text(t) => t
                            .chars()
                            .all(|c| c.is_whitespace() || matches!(c, '|' | '·')),
                        Node::Element(el) => el.name() == "br",
                        _ => false,
                    }
            }) {
                break;
            }
            target = parent;
        }
        doc.tree.get_mut(target.id()).unwrap().detach();
    }
    doc.root_element().inner_html()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{assets, markdown};

    #[test]
    fn recognizes_badge_endpoints_including_camo_without_hiding_charts() {
        fn camo(original: &str) -> String {
            let hex: String = original.bytes().map(|b| format!("{b:02x}")).collect();
            format!("https://camo.githubusercontent.com/digest/{hex}")
        }
        for url in [
            "https://img.shields.io/github/stars/org/repo?style=social",
            "https://github.com/org/repo/actions/workflows/test.yml/badge.svg?branch=main",
            "https://codecov.io/gh/org/repo/branch/main/graph/badge.svg?token=test",
            "https://coveralls.io/repos/github/org/repo/badge.svg",
            "https://gitlab.com/org/repo/badges/main/coverage.svg",
            "https://circleci.com/gh/org/repo.svg?style=svg",
            "https://api.star-history.com/badge?repo=org/repo",
            "https://trendshift.io/api/badge/repositories/123",
        ] {
            assert!(is_badge(url), "{url}");
            assert!(is_badge(&camo(url)), "{url}");
        }
        assert!(is_badge("//badgen.net/github/stars/org/repo"));
        for url in [
            "https://api.star-history.com/svg?repos=org/repo",
            "https://circleci.com/docs/images/pipeline.png",
            "https://example.org/ci.svg?ref=img.shields.io",
            "https://img.shields.io.example.org/github/stars/test",
            "https://camo.githubusercontent.com/digest/not-hex",
            "https://github.com/org/repo/raw/main/coverage.png",
            "docs/icon.png",
        ] {
            assert!(!is_badge(url), "{url}");
            assert!(!is_badge(&camo(url)), "{url}");
        }
    }

    #[test]
    fn omits_badge_rows_and_empty_links_but_keeps_text_and_real_images() {
        for input in [
            "[![Stars](https://img.shields.io/github/stars/a/b)](https://github.com/a/b/stargazers) | ![CI](https://github.com/a/b/actions/workflows/ci.yml/badge.svg)\n\n[文档 ![Coverage](https://codecov.io/gh/a/b/graph/badge.svg)](https://example.org/docs) ![CI](chart.svg)",
            "<!--pagehub:html-->\n<p><a href='https://github.com/a/b/stargazers'><img src='https://img.shields.io/github/stars/a/b' alt='Stars'></a><br><img src='https://github.com/a/b/actions/workflows/ci.yml/badge.svg'></p><p><a href='https://example.org/docs'>文档<img alt='Coverage' src='https://codecov.io/gh/a/b/graph/badge.svg'></a><img width='16' height='16' alt='CI' src='chart.svg'></p>",
        ] {
            assert_eq!(assets::image_sources(input), ["chart.svg"]);
            let html = markdown::render_refs(input, &[]).unwrap();
            assert_eq!(html.matches("<p>").count(), 1, "{html}");
            assert_eq!(html.matches("<img").count(), 1, "{html}");
            assert!(html.contains("pagehub-image:missing-") && html.contains("文档") && html.contains("example.org/docs"), "{html}");
            for unwanted in ["stargazers", "Stars", "Coverage", MARKER] {
                assert!(!html.contains(unwanted), "{html}");
            }
        }
    }
}
