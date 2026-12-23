mod article;

use scraper::{Html, Selector};
use std::{borrow::Cow, collections::HashMap};
use url::Url;

// Keep the discriminator inside the body so older databases, backups and sync
// records carry it atomically. Unmarked bodies always remain Markdown.
pub const PREFIX: &str = "<!--pagehub:html-->\n";
// Keep the opt-in across editing, sync and export. Even a manually supplied
// marker still goes through the full attribute and CSS value filters.
const ELEMENT: &str = "<!--pagehub:element-->\n";
// New ordinary captures preserve safe typographic styles. Legacy HTML keeps its original rendering policy.
const ARTICLE: &str = "<!--pagehub:article-->\n";

pub fn fragment(body: &str) -> Option<&str> {
    body.strip_prefix(PREFIX)
}

pub fn plain(body: &str) -> Cow<'_, str> {
    let Some(html) = fragment(body) else {
        return body.into();
    };
    Html::parse_fragment(html.strip_prefix(ELEMENT).or_else(|| html.strip_prefix(ARTICLE)).unwrap_or(html))
        .root_element()
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .into()
}

pub fn images(html: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    Html::parse_fragment(html)
        .select(&Selector::parse("img[src]").unwrap())
        .filter_map(|img| img.attr("src"))
        .filter(|src| seen.insert(*src))
        .map(str::to_owned)
        .collect()
}

pub fn capture(input: &str, url: &str) -> Result<String, String> {
    capture_fragment(input, url, false)
}

pub fn capture_element(input: &str, url: &str) -> Result<String, String> {
    capture_fragment(input, url, true)
}

fn capture_fragment(input: &str, url: &str, selected: bool) -> Result<String, String> {
    let mut doc = Html::parse_fragment(input);
    let targets: Vec<_> = doc
        .select(&Selector::parse("img, .code-snippet__line-index, [hidden], [aria-hidden=true]").unwrap())
        .map(|node| node.id())
        .collect();
    let base = Url::parse(url).ok();
    for id in targets {
        let mut node = doc.tree.get_mut(id).unwrap();
        let scraper::Node::Element(el) = node.value() else {
            continue;
        };
        if el.name() != "img"
            || el.attr("hidden").is_some()
            || el.attr("aria-hidden") == Some("true")
        {
            node.detach();
            continue;
        }
        let source = [
            "data-original",
            "data-src",
            "data-echo",
            "data-lazy-src",
            "data-actualsrc",
            "_src",
            "src",
        ]
        .into_iter()
        .filter_map(|key| el.attr(key))
        .chain(el.attr("srcset").into_iter().flat_map(|set| {
            set.split(',').filter_map(|candidate| candidate.split_whitespace().next())
        }))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .find_map(|value| {
            let image = Url::options().base_url(base.as_ref()).parse(value).ok()?;
            matches!(image.scheme(), "http" | "https").then(|| image.to_string())
        });
        el.attrs.retain(|(name, _)| name.local.as_ref() != "src");
        if let Some(src) = source {
            let mut name = el.name.clone();
            name.ns = "".into();
            name.local = "src".into();
            el.attrs.push((name, src.into()));
        }
    }
    // Strip recognizable page chrome before class/id information is lost.
    // Keep generic asides, headers and footers: they may be part of the article.
    if !selected {
        let chrome = Selector::parse(concat!(
            "nav,[role=navigation],[role=toolbar],[role=menu],[role=menubar],",
            "[data-testid=reply],[data-testid=retweet],[data-testid=like],",
            "[data-testid=unlike],[data-testid=bookmark],[data-testid=share],",
            ".share-buttons,.social-share,.post-share,.article-share,.article-actions,",
            ".related-posts,.related-articles,.recommended-posts,.comments-area,",
            "#comments,#disqus_thread,.comment-list,.comment-section,.advertisement"
        )).unwrap();
        let ids: Vec<_> = doc.select(&chrome).map(|node| node.id()).collect();
        for id in ids {
            doc.tree.get_mut(id).unwrap().detach();
        }
    }
    // Inline hidden content is removed as well. WeChat deliberately hides
    // its article root until scripts run; that root is a known exception.
    let hidden: Vec<_> = doc.select(&Selector::parse("[style]").unwrap())
        .filter(|node| node.attr("id") != Some("js_content"))
        .filter(|node| node.attr("style").unwrap_or("").split(';').any(|decl| {
            let Some((key, value)) = decl.split_once(':') else { return false; };
            let key = key.trim().to_ascii_lowercase();
            let value = value.split('!').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!((key.as_str(), value.as_str()), ("display", "none") | ("visibility", "hidden" | "collapse"))
        }))
        .map(|node| node.id()).collect();
    for id in hidden {
        doc.tree.get_mut(id).unwrap().detach();
    }
    article::prepare_code(&mut doc);
    let wechat = base.as_ref().and_then(Url::host_str) == Some("mp.weixin.qq.com");
    let html = compact(&sanitize(&doc.root_element().inner_html(), base, None, selected, true), selected, wechat);
    let marker = if selected { ELEMENT } else { ARTICLE };
    let body = format!("{PREFIX}{marker}{html}");
    if plain(&body).trim().is_empty() && images(&html).is_empty() {
        return Err("网页没有可读取的正文".into());
    }
    Ok(body)
}

pub fn clean(html: &str, base: Option<Url>, assets: Option<HashMap<String, String>>) -> String {
    match html.strip_prefix(ELEMENT) {
        Some(fragment) => sanitize(fragment, base, assets, true, true),
        None => match html.strip_prefix(ARTICLE) {
            Some(fragment) => sanitize(fragment, base, assets, false, true),
            None => sanitize(html, base, assets, false, false),
        },
    }
}

// Apply the same structural repairs to older captures for knowledge retrieval
// without changing the stored source or reader annotation anchors.
pub fn for_markdown(fragment: &str, url: &str) -> String {
    let base = Url::parse(url).ok();
    let wechat = base.as_ref().and_then(Url::host_str) == Some("mp.weixin.qq.com");
    compact(&clean(fragment, base, None), false, wechat)
}

fn compact(html: &str, selected: bool, wechat: bool) -> String {
    use scraper::Node;
    let mut doc = Html::parse_fragment(html);
    if !selected { article::simplify(&mut doc, wechat); }
    let wrappers = Selector::parse("span,mark,div,section,article,main").unwrap();
    let ids: Vec<_> = doc.select(&wrappers).map(|node| node.id()).collect();
    // Descendants first, so nested wrappers collapse in one pass.
    for id in ids.into_iter().rev() {
        let mut node = doc.tree.get_mut(id).unwrap();
        let Node::Element(el) = node.value() else { continue; };
        // Browsers paint <mark> yellow even without an inline background.
        if el.name() == "mark" {
            el.name.local = "span".into();
        }
        if el.attrs().next().is_some() { continue; }
        let is_span = el.name() == "span";
        let node = doc.tree.get(id).unwrap();
        let block_only = node.children().all(|child| match child.value() {
            Node::Text(text) => text.text.chars().all(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n')),
            Node::Element(el) => matches!(el.name(),
                "article" | "aside" | "blockquote" | "div" | "dl" | "details" |
                "figure" | "footer" | "header" | "h1" | "h2" | "h3" | "h4" |
                "h5" | "h6" | "hr" | "main" | "ol" | "p" | "pre" | "section" | "table" | "ul"),
            _ => false,
        });
        // Spans are inline-transparent. Only unwrap a block wrapper if it
        // contains blocks already; loose text and <br> require its boundary.
        if !is_span && !block_only { continue; }
        let children: Vec<_> = node.children().map(|child| child.id()).collect();
        for child in children {
            doc.tree.get_mut(id).unwrap().insert_id_before(child);
        }
        doc.tree.get_mut(id).unwrap().detach();
    }
    doc.root_element().inner_html()
}

// WebView's CSP disallows inline style attributes. Transport only the already
// filtered declarations as data, then apply them with the DOM style API.
pub fn for_webview(html: String) -> String {
    if !html.contains(" style=\"") {
        return html;
    }
    let mut doc = Html::parse_fragment(&html);
    let styled: Vec<_> = doc
        .select(&Selector::parse("[style]").unwrap())
        .map(|node| node.id())
        .collect();
    for id in styled {
        if let scraper::Node::Element(el) = doc.tree.get_mut(id).unwrap().value() {
            for (name, _) in &mut el.attrs {
                if name.local.as_ref() == "style" {
                    name.local = "data-pagehub-style".into();
                }
            }
        }
    }
    doc.root_element().inner_html()
}

fn sanitize(
    html: &str,
    base: Option<Url>,
    assets: Option<HashMap<String, String>>,
    selected: bool,
    styled: bool,
) -> String {
    let mut builder = ammonia::Builder::default();
    if styled {
        builder
            .add_tags(&["section", "main", "tfoot"])
            .add_generic_attributes(&["style", "dir"])
            .add_tag_attributes("ol", &["reversed", "type"])
            .add_tag_attributes("li", &["value"])
            .add_tag_attributes("time", &["datetime"])
            .add_tag_attributes("pre", &["data-lang"]);
    }
    builder
        .url_schemes(["https", "http"].into_iter().collect())
        .add_clean_content_tags(&[
            "iframe", "object", "noscript", "template", "form", "button", "audio", "video",
        ])
        .add_tag_attributes("details", &["open"])
        .attribute_filter(move |tag, key, value| {
            if key == "data-lang" {
                return article::language(value).map(Cow::Borrowed);
            }
            if key == "style" {
                return (if selected { element_style(value) } else { article_style(value) }).map(Cow::Owned);
            }
            if tag == "img" && key == "src" {
                if let Some(map) = &assets {
                    return map.get(value).map(|s| Cow::Owned(s.clone()));
                }
            }
            if key == "href" || key == "src" {
                let url = Url::options().base_url(base.as_ref()).parse(value).ok()?;
                return matches!(url.scheme(), "https" | "http")
                    .then(|| Cow::Owned(url.to_string()));
            }
            Some(Cow::Borrowed(value))
        })
        .clean(html)
        .to_string()
}

// Layout belongs to the reader. Only keep inline emphasis and foreground color.
fn article_style(style: &str) -> Option<String> {
    let mut safe = Vec::new();
    for decl in style.split(';').take(48) {
        let Some((key, value)) = decl.split_once(':') else { continue; };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_ascii_lowercase();
        let value = value.trim_end_matches("!important").trim();
        let key = match key.as_str() {
            "text-decoration" => "text-decoration-line",
            "color" | "font-weight" | "font-style" | "text-decoration-line" => key.as_str(),
            _ => continue,
        };
        let declaration = format!("{key}:{value}");
        if key == "color" {
            if !article::accent(value) { continue; }
        } else if element_style(&declaration).is_none() {
            continue;
        }
        safe.push(declaration);
    }
    (!safe.is_empty()).then(|| safe.join(";"))
}

// Accept only the small grammar emitted by the element picker. The input can
// also come from an edited, imported or synced body. Never pass arbitrary CSS
// functions, escapes, at-rules, positioning or external resources through.
fn element_style(style: &str) -> Option<String> {
    fn pixels(value: &str, min: f32, max: f32) -> bool {
        value.strip_suffix("px").is_some_and(|n| {
            n.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && n.parse::<f32>().is_ok_and(|n| (min..=max).contains(&n))
        })
    }
    fn color(value: &str) -> bool {
        if let Some(hex) = value.strip_prefix('#') {
            return matches!(hex.len(), 3 | 4 | 6 | 8)
                && hex.bytes().all(|b| b.is_ascii_hexdigit());
        }
        value
            .strip_prefix("rgb(")
            .or_else(|| value.strip_prefix("rgba("))
            .and_then(|v| v.strip_suffix(')'))
            .is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b",. ".contains(&b)))
    }
    fn border(value: &str) -> bool {
        let mut parts = value.splitn(3, ' ');
        pixels(parts.next().unwrap_or(""), 0.0, 12.0)
            && matches!(parts.next(), Some("solid" | "double" | "dotted" | "dashed"))
            && color(parts.next().unwrap_or(""))
    }
    let mut safe = Vec::new();
    for declaration in style.split(';').take(48) {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if value.is_empty() || value.len() > 256 {
            continue;
        }
        let allowed = match name {
            "color" => color(value),
            "font-family" => value
                .chars()
                .all(|c| c.is_alphanumeric() || " ,-'\"_".contains(c)),
            "font-size" => pixels(value, 8.0, 80.0),
            "font-style" => matches!(value, "normal" | "italic" | "oblique"),
            "font-weight" => {
                matches!(value, "normal" | "bold")
                    || value
                        .parse::<u16>()
                        .is_ok_and(|n| (100..=1000).contains(&n))
            }
            "line-height" => value == "normal" || pixels(value, 8.0, 120.0),
            "letter-spacing" => value == "normal" || pixels(value, 0.0, 12.0),
            "white-space" => matches!(
                value,
                "normal" | "pre" | "pre-wrap" | "pre-line" | "break-spaces"
            ),
            "text-align" => matches!(
                value,
                "left" | "right" | "start" | "end" | "center" | "justify"
            ),
            "text-decoration-line" => value
                .split_ascii_whitespace()
                .all(|v| matches!(v, "none" | "underline" | "line-through" | "overline")),
            "display" => matches!(value, "inline-block" | "block" | "flex" | "inline-flex"),
            "flex-direction" => {
                matches!(value, "row" | "column" | "row-reverse" | "column-reverse")
            }
            "flex-wrap" => value == "wrap",
            "border-top" | "border-right" | "border-bottom" | "border-left" => border(value),
            "text-indent" | "border-radius" | "gap" | "padding-top" | "padding-bottom"
            | "padding-left" | "padding-right" | "margin-top" | "margin-bottom" | "margin-left"
            | "margin-right" => pixels(value, 0.0, 64.0),
            _ => false,
        };
        if allowed {
            safe.push(format!("{name}:{value}"));
        }
    }
    (!safe.is_empty()).then(|| safe.join(";"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_styles_survive_storage_rendering_and_export_only_when_safe() {
        let input = r##"<section onclick="run()" style="color:rgb(41, 77, 58);background-color:#ffffff;position:fixed;top:0;background-image:url(https://tracker);padding-left:12px;border-left:2px solid rgb(12, 34, 56)">
        <p style="text-align:center;font-size:18px;line-height:27px;font-family:&quot;Microsoft YaHei&quot;, sans-serif;opacity:0;width:100vw">标题</p>
        <a href="/docs" style="text-decoration-line:underline">链接</a><script>run()</script></section>"##;
        let url = "https://example.org/article";
        let ordinary = capture(input, url).unwrap();
        assert!(!ordinary.contains("text-align:"));
        assert!(!ordinary.contains("position:"));
        assert!(!ordinary.contains("padding-left:"));
        assert!(!ordinary.contains("font-family:"));
        assert!(!ordinary.contains(ELEMENT));
        let body = capture_element(input, url).unwrap();
        let exported = crate::markdown::render(&body, &[]).unwrap();
        let reader = for_webview(crate::markdown::render_refs(&body, &[]).unwrap());
        assert!(reader.contains("data-pagehub-style="));
        assert!(!reader.contains(" style="));
        assert!(exported.contains(" style="));
        for html in [&body, &reader, &exported] {
            for keep in [
                "<section",
                "color:rgb(41, 77, 58)",
                "border-left:2px solid",
                "text-align:center",
                "Microsoft YaHei",
                "font-size:18px",
                "line-height:27px",
                "https://example.org/docs",
            ] {
                assert!(html.contains(keep), "{html}");
            }
            for drop in [
                "background",
                "script",
                "onclick",
                "run()",
                "position:",
                "tracker",
                "opacity:",
                "100vw",
            ] {
                assert!(!html.contains(drop), "{html}");
            }
        }
        let markdown = crate::export::as_markdown(&body, url).unwrap();
        assert!(markdown.contains("[链接](https://example.org/docs)"));
        assert!(!markdown.contains("rgb("));
    }

    #[test]
    fn ordinary_article_compacts_noise_without_losing_structure_or_text() {
        let input = r##"<article class="page" data-framework="app"><nav>站点导航</nav><div class="article-shell"><div data-id="1"><h2><span>章节标题</span></h2><p><span><span>中文</span></span><span>正文</span> 与 <strong>bold</strong> <span style="text-decoration:underline;color:#235799;position:fixed">强调</span><br>下一行</p><div>独立块一</div><div>独立块二</div><ul><li>第一项<ol start="3"><li>嵌套子项</li></ol></li><li>第二项</li></ul><blockquote><p>引文</p></blockquote><pre><code><span>if (x &lt; 2) {</span>
    <span>return x;</span>

}</code></pre><table><caption>表格标题</caption><thead><tr><th scope="col" colspan="2">列标题</th></tr></thead><tbody><tr><td rowspan="2">合并内容</td><td>单元格</td></tr><tr><td>第二行</td></tr></tbody><tfoot><tr><td colspan="2">合计</td></tr></tfoot></table><figure><img data-src="/image.png" src="data:image/png;base64,AA" alt="图示"><figcaption>图注</figcaption></figure><details open><summary>附加信息</summary><p>附注</p></details><p><ruby>汉<rt>hàn</rt></ruby> H<sub>2</sub>O x<sup>2</sup></p><div class="share-buttons">分享控件</div><div id="comments">评论区域</div><span style="display:none">隐藏内容</span><script>alert(1)</script></div></div></article>"##;
        let body = capture(input, "https://example.org/article").unwrap();
        let html = fragment(&body).unwrap();
        for keep in [
            "<h2>章节标题</h2>", "中文正文 与 ", "<strong>bold</strong>",
            "text-decoration-line:underline;color:#235799", "<br>下一行",
            "<p>独立块一</p><p>独立块二</p>", r#"<ol start="3">"#,
            "<blockquote>", "<caption>表格标题</caption>", r#"colspan="2""#,
            r#"rowspan="2""#, "<tfoot>", "<figcaption>图注</figcaption>",
            "<details open", "<ruby>", "<sub>2</sub>", "<sup>2</sup>",
        ] {
            assert!(html.contains(keep), "missing {keep}: {html}");
        }
        for drop in ["data-framework", "data-id", "article-shell", "<span><span>",
            "站点导航", "分享控件", "评论区域", "隐藏内容", "position:", "alert(1)"] {
            assert!(!html.contains(drop), "unexpected {drop}: {html}");
        }
        assert_eq!(images(html), ["https://example.org/image.png"]);
        let doc = Html::parse_fragment(html);
        let code = doc.select(&Selector::parse("pre code").unwrap()).next().unwrap();
        assert_eq!(code.text().collect::<String>(), "if (x < 2) {
    return x;

}");
        let rendered = crate::markdown::render_refs(&body, &[]).unwrap();
        assert!(rendered.contains("text-decoration-line:underline;color:#235799"));
        assert!(rendered.contains("<figcaption>图注</figcaption>"));
        assert!(for_webview(rendered).contains("data-pagehub-style="));
        eprintln!("rich article fixture: {} -> {} bytes ({:.1}% reduction)", input.len(), html.len(), (1.0 - html.len() as f64 / input.len() as f64) * 100.0);
        assert!(html.len() < input.len());
    }

    #[test]
    fn image_sources_fall_back_from_invalid_lazy_urls() {
        let body = capture(r#"<figure><img data-src="javascript:bad()" src="/real.png"><figcaption>图注</figcaption></figure><img src="data:image/png;base64,AAA" srcset="/wide.png 2x, /small.png 1x">"#, "https://example.org/a").unwrap();
        assert_eq!(images(fragment(&body).unwrap()), ["https://example.org/real.png", "https://example.org/wide.png"]);
        assert!(!body.contains("javascript:"));
    }

    #[test]
    fn nested_wrappers_do_not_add_spaces_or_remove_breaks() {
        let input = "<div><p>A<span><span>B</span></span><span> </span>C&nbsp;D</p><div><br></div><p>后续</p></div>";
        let body = capture(input, "https://example.org/").unwrap();
        let html = fragment(&body).unwrap();
        assert!(html.contains("<p>AB C D</p>") || html.contains("<p>AB C&nbsp;D</p>"), "{html}");
        assert!(!html.contains("<div><br></div>"));
        assert!(!html.contains("<span"));
    }

    #[test]
    fn captures_remove_backgrounds_and_keep_text_emphasis() {
        let input = r##"<div style="background-color:#fff;color:#123456"><p style="background:yellow;font-weight:bold;background-color:rgb(255, 255, 255)"><mark style="font-style:italic;color:#f00">正文</mark></p></div><table><tr><td bgcolor="red">表格</td></tr></table>"##;
        for capture_fn in [capture, capture_element] {
            let body = capture_fn(input, "https://example.org/").unwrap();
            for keep in ["color:#123456", "color:#f00", "正文", "表格"] {
                assert!(body.contains(keep), "{body}");
            }
            if body.contains(ARTICLE) {
                assert!(body.contains("<strong>") && body.contains("<em>"), "{body}");
            } else {
                assert!(body.contains("font-weight:bold") && body.contains("font-style:italic"));
            }
            for drop in ["background", "bgcolor", "<mark"] {
                assert!(!body.contains(drop), "{body}");
            }
        }
    }

    #[test]
    fn ordinary_style_policy_preserves_typography_but_rejects_layout_and_resources() {
        let input = r#"<article><p style="color:RED;font-size:1.25em;line-height:1.5;text-indent:2em;text-align:center;position:absolute;display:flex;background-image:url(https://evil);font-family:evil">正文</p><p style="font-size:999em;color:var(--x);white-space:pre-wrap">  代码</p></article>"#;
        let body = capture(input, "https://example.org/").unwrap();
        assert!(body.contains("color:red"));
        for bad in ["position", "display:", "url(", "font-family", "font-size", "line-height", "text-align", "text-indent", "white-space", "var("] {
            assert!(!body.contains(bad), "{body}");
        }
        let output = crate::markdown::render_refs(&body, &[]).unwrap();
        assert!(output.contains("color:red"));
        let edited = format!(r#"{PREFIX}{ARTICLE}<p style="background-color:url(https://evil);color:red" data-pagehub-style="position:fixed">文字</p>"#);
        assert_eq!(crate::markdown::render_refs(&edited, &[]).unwrap(), r#"<p style="color:red">文字</p>"#);
    }

    #[test]
    fn selected_element_keeps_meaningful_wrappers_and_existing_notes_are_not_compacted() {
        let body = capture_element(r#"<section><div style="padding-left:12px"><p><span>文字</span></p></div></section>"#, "https://example.org/").unwrap();
        assert!(body.contains(r#"<div style="padding-left:12px"><p>文字</p></div>"#));
        let legacy = format!("{PREFIX}<div><p><span>旧文</span></p></div>");
        assert_eq!(crate::markdown::render_refs(&legacy, &[]).unwrap(), "<div><p><span>旧文</span></p></div>");
    }

    #[test]
    fn edited_element_styles_are_checked_again() {
        let html = format!(
            r#"{PREFIX}{ELEMENT}<p data-pagehub-style="position:fixed" style="color:var(--ink);background-color:url(https://tracker);display:none;line-height:9000px;font-family:u\72l(bad);border-left:1px solid url(bad);padding-left:99999px">正文</p>"#
        );
        assert_eq!(
            crate::markdown::render_refs(&html, &[]).unwrap(),
            "<p>正文</p>"
        );
        assert!(capture_element("<div><br></div>", "https://example.org").is_err());
    }

    #[test]
    fn preserves_structure_and_replaces_only_archived_images() {
        let body = capture(r#"<details open><summary>标题</summary><table><tr><td colspan="2">甲</td></tr></table>
          <a href="../docs">文档</a><figure><img data-src="/i?a=1&amp;b=2" src="fake"><figcaption>图注</figcaption></figure></details>"#, "https://example.org/x/y").unwrap();
        let html = fragment(&body).unwrap();
        assert_eq!(images(html), ["https://example.org/i?a=1&b=2"]);
        let refs = [crate::image_store::ImageRef {
            source: images(html)[0].clone(),
            hash: "a".repeat(64),
            mime: "image/png".into(),
            size: 10,
        }];
        let output = crate::markdown::render_refs(&body, &refs).unwrap();
        for part in [
            "<details open",
            "<summary>",
            "colspan=\"2\"",
            "<figcaption>",
            "https://example.org/docs",
            "pagehub-image:",
        ] {
            assert!(output.contains(part), "{output}");
        }
        assert!(!output.contains("example.org/i"));
        assert!(crate::export::as_markdown(&body, "")
            .unwrap()
            .contains("[文档](https://example.org/docs)"));
    }

    #[test]
    fn filters_untrusted_editor_html_without_reinterpreting_markdown() {
        let body = format!(
            r#"{PREFIX}<script>alert(1)</script><p onclick="bad()" style="color:red">**原文**</p><img src="https://example.org/tracker"><a href="javascript:bad()">链接</a>"#
        );
        let output = crate::markdown::render_refs(&body, &[]).unwrap();
        for bad in ["script", "bad()", "tracker", "style=", "<strong>"] {
            assert!(!output.contains(bad), "{output}");
        }
        assert!(output.contains("**原文**"));
        assert!(crate::markdown::render_refs("**原文**", &[])
            .unwrap()
            .contains("<strong>原文</strong>"));
    }
}
