use scraper::{
    node::{Element, Text},
    ElementRef, Html, Node, Selector,
};

pub(super) fn language(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 40
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+#-_".contains(&b)))
    .then_some(value)
}

// Don't turn a site's default black/gray or white-on-color text into a reader override.
pub(super) fn accent(value: &str) -> bool {
    if matches!(
        value,
        "red"
            | "green"
            | "blue"
            | "orange"
            | "yellow"
            | "purple"
            | "brown"
            | "navy"
            | "teal"
            | "maroon"
            | "olive"
            | "lime"
            | "aqua"
            | "fuchsia"
    ) {
        return true;
    }
    let mut rgb = [0u8; 3];
    if let Some(hex) = value.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let width = if hex.len() <= 4 { 1 } else { 2 };
        for (i, channel) in rgb.iter_mut().enumerate() {
            *channel = u8::from_str_radix(&hex[i * width..(i + 1) * width], 16).unwrap()
                * if width == 1 { 17 } else { 1 };
        }
        if hex[3 * width..].starts_with('0') {
            return false;
        }
    } else {
        let Some(args) = value
            .strip_prefix("rgb(")
            .or_else(|| value.strip_prefix("rgba("))
            .and_then(|s| s.strip_suffix(')'))
        else {
            return false;
        };
        let mut parts = args.split(',').map(str::trim);
        for channel in &mut rgb {
            let Some(n) = parts.next().and_then(|v| v.parse::<u8>().ok()) else {
                return false;
            };
            *channel = n;
        }
        if let Some(alpha) = parts.next() {
            if parts.next().is_some() || !alpha.parse::<f32>().is_ok_and(|v| v > 0.0 && v <= 1.0) {
                return false;
            }
        }
    }
    rgb.iter().max().unwrap() - rgb.iter().min().unwrap() >= 12
}

fn text(value: String) -> Node {
    Node::Text(Text { text: value.into() })
}

fn tag(source: &Element, name: &str) -> Node {
    let mut qualified = source.name.clone();
    qualified.local = name.into();
    Node::Element(Element::new(qualified, Vec::new()))
}

fn code_text(root: ElementRef<'_>) -> String {
    let mut code = String::new();
    for child in root.descendants() {
        match child.value() {
            Node::Text(t) => code.push_str(t),
            Node::Element(el) if el.name() == "br" => code.push('\n'),
            _ => {}
        }
    }
    code.replace('\u{a0}', " ")
}

// Class names will be discarded by the sanitizer. Record the language and turn
// WeChat's one-code-node-per-line representation into a single text node.
pub(super) fn prepare_code(doc: &mut Html) {
    let selector = Selector::parse("pre").unwrap();
    let code_selector = Selector::parse("code").unwrap();
    let ids: Vec<_> = doc.select(&selector).map(|p| p.id()).collect();
    for id in ids {
        let pre = ElementRef::wrap(doc.tree.get(id).unwrap()).unwrap();
        let classes = |el: ElementRef<'_>| {
            el.value()
                .classes()
                .find_map(|s| {
                    s.strip_prefix("language-")
                        .or_else(|| s.strip_prefix("lang-"))
                })
                .and_then(language)
                .map(str::to_owned)
        };
        let lang = pre
            .attr("data-lang")
            .and_then(language)
            .map(str::to_owned)
            .or_else(|| classes(pre))
            .or_else(|| pre.select(&code_selector).find_map(classes));
        let lines = pre.value().classes().any(|c| c == "code-snippet__js")
            && pre.children().all(|n| match n.value() {
                Node::Element(el) => el.name() == "code",
                Node::Text(t) => t.trim().is_empty(),
                Node::Comment(_) => true,
                _ => false,
            });
        if lines {
            let code = pre
                .child_elements()
                .map(|line| {
                    let mut value = code_text(line);
                    if value.ends_with('\n') {
                        value.pop();
                    }
                    value
                })
                .collect::<Vec<_>>()
                .join("\n");
            let children: Vec<_> = pre.children().map(|n| n.id()).collect();
            for child in children {
                doc.tree.get_mut(child).unwrap().detach();
            }
            doc.tree.get_mut(id).unwrap().append(text(code));
        }
        if let Some(lang) = lang {
            let mut node = doc.tree.get_mut(id).unwrap();
            let Node::Element(el) = node.value() else {
                continue;
            };
            if el.attr("data-lang").is_none() {
                let mut attr = el.name.clone();
                attr.ns = "".into();
                attr.local = "data-lang".into();
                el.attrs.push((attr, lang.into()));
            }
        }
    }
}

fn wechat_headings(doc: &mut Html) {
    // Some editors place an empty heading before a decorative quote containing
    // the actual bold heading. Never promote ordinary quotes or discard links.
    let bold = Selector::parse("strong,b").unwrap();
    let rich = Selector::parse("a,img,pre,code,table,ul,ol,hr,figure").unwrap();
    let decorated = Selector::parse("blockquote,section").unwrap();
    let adjacent = Selector::parse("h1 + blockquote,h2 + blockquote,h3 + blockquote,h4 + blockquote,h5 + blockquote,h6 + blockquote").unwrap();
    let candidates: Vec<_> = doc
        .select(&adjacent)
        .filter(|quote| quote.select(&decorated).next().is_some())
        .filter_map(|quote| {
            let heading = quote.prev_siblings().find_map(ElementRef::wrap)?;
            if heading.text().any(|s| !s.trim().is_empty())
                || heading.select(&rich).next().is_some()
                || quote.select(&rich).next().is_some()
            {
                return None;
            }
            let title = quote.text().collect::<String>();
            let title = title.trim();
            if title.is_empty()
                || title.chars().count() > 80
                || quote
                    .select(&bold)
                    .next()?
                    .text()
                    .collect::<String>()
                    .trim()
                    != title
            {
                return None;
            }
            Some((heading.id(), quote.id(), title.to_owned()))
        })
        .collect();
    for (heading, quote, title) in candidates {
        let children: Vec<_> = doc
            .tree
            .get(heading)
            .unwrap()
            .children()
            .map(|n| n.id())
            .collect();
        for id in children {
            doc.tree.get_mut(id).unwrap().detach();
        }
        doc.tree.get_mut(heading).unwrap().append(text(title));
        doc.tree.get_mut(quote).unwrap().detach();
    }
}

pub(super) fn simplify(doc: &mut Html, wechat: bool) {
    if wechat {
        wechat_headings(doc);
    }
    let media = Selector::parse("img,hr").unwrap();
    let pre_ids: Vec<_> = doc
        .select(&Selector::parse("pre").unwrap())
        .map(|p| p.id())
        .collect();
    for id in pre_ids {
        let pre = ElementRef::wrap(doc.tree.get(id).unwrap()).unwrap();
        if pre.select(&media).next().is_some() {
            continue;
        }
        let code = code_text(pre);
        let wrapper = tag(pre.value(), "code");
        let children: Vec<_> = pre.children().map(|n| n.id()).collect();
        for child in children {
            doc.tree.get_mut(child).unwrap().detach();
        }
        let mut node = doc.tree.get_mut(id).unwrap();
        if let Node::Element(el) = node.value() {
            el.attrs.retain(|(k, _)| k.local.as_ref() != "style");
        }
        node.append(wrapper).append(text(code));
    }
    let nodes: Vec<_> = doc
        .select(
            &Selector::parse(
                "[style],span,mark,strong,em,p,div,section,blockquote,h1,h2,h3,h4,h5,h6,b,i",
            )
            .unwrap(),
        )
        .map(|el| el.id())
        .collect();
    for id in nodes.into_iter().rev() {
        let el = ElementRef::wrap(doc.tree.get(id).unwrap()).unwrap();
        let name = el.value().name();
        if matches!(name, "span" | "mark" | "strong" | "em" | "b" | "i") && !el.has_children() {
            doc.tree.get_mut(id).unwrap().detach();
            continue;
        }
        let container = matches!(name, "div" | "section" | "article" | "main" | "blockquote");
        let inline_children = el.child_elements().all(|c| {
            matches!(
                c.value().name(),
                "a" | "b"
                    | "br"
                    | "code"
                    | "del"
                    | "em"
                    | "i"
                    | "img"
                    | "mark"
                    | "s"
                    | "small"
                    | "span"
                    | "strong"
                    | "sub"
                    | "sup"
                    | "u"
            )
        });
        if (container || matches!(name, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"))
            && el.children().all(|n| match n.value() {
                Node::Text(t) => t.trim().trim_matches(['\u{200b}', '\u{feff}']).is_empty(),
                Node::Element(child) => child.name() == "br",
                _ => false,
            })
        {
            doc.tree.get_mut(id).unwrap().detach();
            continue;
        }
        let mut wrappers = Vec::new();
        let style = el.attr("style").unwrap_or_default();
        let mut keep = Vec::new();
        for decl in style.split(';').filter(|v| !v.is_empty()) {
            let Some((key, value)) = decl.split_once(':') else {
                continue;
            };
            match key {
                "color"
                    if el
                        .ancestors()
                        .filter_map(ElementRef::wrap)
                        .filter_map(|p| p.attr("style"))
                        .flat_map(|style| style.split(';'))
                        .find(|s| s.starts_with("color:"))
                        == Some(decl) =>
                {
                    continue
                }
                "font-weight" if value != "bold" && value.parse::<u16>().unwrap_or(0) < 600 => {
                    continue
                }
                "font-style" if value == "normal" => continue,
                "font-weight" | "font-style"
                    if inline_children
                        && matches!(
                            name,
                            "span"
                                | "mark"
                                | "p"
                                | "a"
                                | "div"
                                | "section"
                                | "strong"
                                | "em"
                                | "b"
                                | "i"
                                | "li"
                                | "td"
                                | "th"
                        ) =>
                {
                    let kind = if key == "font-weight" { "strong" } else { "em" };
                    if !matches!(
                        (kind, name),
                        ("strong", "strong" | "b") | ("em", "em" | "i")
                    ) && !wrappers.contains(&kind)
                    {
                        wrappers.push(kind);
                    }
                }
                _ => keep.push(decl),
            }
        }
        let keep = keep.join(";");
        let rename = match name {
            "b" => Some("strong"),
            "i" => Some("em"),
            "section" | "div" if inline_children => Some("p"),
            _ => None,
        };
        let children: Vec<_> = if wrappers.is_empty() {
            vec![]
        } else {
            el.children().map(|n| n.id()).collect()
        };
        let mut parent = id;
        for wrapper in wrappers {
            let value = tag(
                doc.tree.get(id).unwrap().value().as_element().unwrap(),
                wrapper,
            );
            parent = doc.tree.get_mut(parent).unwrap().append(value).id();
        }
        for child in children {
            doc.tree.get_mut(parent).unwrap().append_id(child);
        }
        let mut node = doc.tree.get_mut(id).unwrap();
        let Node::Element(el) = node.value() else {
            continue;
        };
        if let Some(name) = rename {
            el.name.local = name.into();
        }
        el.attrs.retain_mut(|(k, v)| {
            if k.local.as_ref() != "style" {
                return true;
            }
            *v = keep.as_str().into();
            !keep.is_empty()
        });
    }
}
