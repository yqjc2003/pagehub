//! Transient views of saved articles. All MCP locations are Unicode scalar
//! offsets in the same Markdown that pagehub_read returns, never HTML bytes.
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::{ops::Range, rc::Rc};

fn parser(source: &str) -> Parser<'_> {
    Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
}

// Keep visible text in the same order as the parser. Optional source locations
// allow a match across bold/italic spans to be mapped back to Markdown.
fn visible(
    markdown: &str,
    mut locations: Option<&mut Vec<(usize, usize)>>,
    mut links: Option<&mut String>,
) -> String {
    let mut output = String::new();
    for (event, range) in parser(markdown).into_offset_iter() {
        match event {
            Event::Text(t) | Event::Code(t) => {
                if let Some(map) = locations.as_mut() {
                    map.push((output.len(), range.start));
                }
                output.push_str(&t);
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                if let Some(destinations) = links.as_mut() {
                    destinations.push('\n');
                    destinations.push_str(&dest_url);
                }
            }
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::Item
                | TagEnd::CodeBlock
                | TagEnd::TableRow,
            ) => {
                if !output.ends_with('\n') {
                    output.push('\n');
                }
            }
            Event::End(TagEnd::TableCell) => output.push('\t'),
            _ => {}
        }
    }
    output.truncate(output.trim_end().len());
    output
}

pub fn text(markdown: &str) -> String {
    visible(markdown, None, None)
}

pub fn index_text(body: &str, url: &str) -> String {
    // Preserve searchable links in Markdown notes without indexing the entire
    // source twice. For HTML index only visible text, never layout or image URLs.
    if crate::html_body::fragment(body).is_none() {
        let mut links = String::new();
        let md = crate::markdown::reading_markdown(body, url);
        return visible(&md, None, Some(&mut links)) + &links;
    }
    crate::export::as_markdown(body, url)
        .map(|md| text(&md))
        .unwrap_or_else(|_| crate::html_body::plain(body).into_owned())
}

fn visible_position(source: &str, terms: &[String]) -> Option<usize> {
    let mut starts = Vec::new();
    let lower = visible(source, Some(&mut starts), None).to_ascii_lowercase();
    let pos = terms.iter().filter_map(|term| lower.find(term)).min()?;
    let (start, src) = starts.into_iter().rev().find(|(start, _)| *start <= pos)?;
    let at = src + pos - start;
    Some(if source.is_char_boundary(at) { at } else { src })
}

pub fn excerpt(source: &str, terms: &[String]) -> Option<(String, usize)> {
    let lower = source.to_ascii_lowercase();
    let pos = terms
        .iter()
        .filter_map(|s| lower.find(s))
        .min()
        .or_else(|| visible_position(source, terms))?;
    let offset = source[..pos].chars().count().saturating_sub(20);
    Some((source.chars().skip(offset).take(200).collect(), offset))
}

pub struct Passage {
    pub bytes: Range<usize>,
    pub heading_path: Rc<Vec<String>>,
}

// Block boundaries come from CommonMark, so hashes and blank lines in a fenced
// example do not split the example or create spurious section headings.
pub fn passages(source: &str, sections: bool) -> Vec<Passage> {
    let mut results = Vec::new();
    let mut headings: Vec<(u8, String)> = vec![];
    let mut path = Rc::new(Vec::new());
    let mut start = 0;
    let mut container = 0;
    let mut emit = |range: Range<usize>, path: &Rc<Vec<String>>| {
        let block = source[range.clone()].trim_end();
        if !block.is_empty() {
            results.push(Passage {
                bytes: range.start..range.start + block.len(),
                heading_path: path.clone(),
            });
        }
    };
    for (event, range) in parser(source).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) if container == 0 => {
                if sections {
                    emit(start..range.start, &path);
                    start = range.start;
                }
                let depth = level as u8;
                headings.retain(|(d, _)| *d < depth);
                headings.push((
                    depth,
                    text(&source[range.clone()]).chars().take(160).collect(),
                ));
                path = Rc::new(headings.iter().map(|(_, s)| s.clone()).collect());
                if !sections {
                    emit(range, &path);
                }
            }
            Event::Start(Tag::BlockQuote(_) | Tag::Item | Tag::Table(_) | Tag::CodeBlock(_)) => {
                if container == 0 && !sections {
                    emit(range, &path);
                }
                container += 1;
            }
            Event::End(
                TagEnd::BlockQuote(_) | TagEnd::Item | TagEnd::Table | TagEnd::CodeBlock,
            ) => container -= 1,
            Event::Start(Tag::Paragraph | Tag::HtmlBlock) if container == 0 && !sections => {
                emit(range, &path)
            }
            _ => {}
        }
    }
    if sections {
        emit(start..source.len(), &path);
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_code_tables_and_quotes_stay_whole_with_nested_heading_paths() {
        let md = "前言\n\n# 标题\n\n## **操作**\n\n```md\n# 不是标题\n\n正文\n```\n\n> 引文\n> 第二行\n\n|A|B|\n|-|-|\n|甲|乙|\n\n## 其他\n\n结束";
        let sections = passages(md, true);
        assert_eq!(sections.len(), 4);
        assert_eq!(sections[2].heading_path.as_ref(), &["标题", "操作"]);
        assert_eq!(sections[3].heading_path.as_ref(), &["标题", "其他"]);
        let blocks = passages(md, false);
        let parts: Vec<_> = blocks
            .iter()
            .map(|block| &md[block.bytes.clone()])
            .collect();
        assert_eq!(parts[3], "```md\n# 不是标题\n\n正文\n```");
        assert_eq!(parts[4], "> 引文\n> 第二行");
        assert_eq!(parts[5], "|A|B|\n|-|-|\n|甲|乙|");
        assert_eq!(parts.len(), 8);
    }

    #[test]
    fn inline_emphasis_does_not_break_search_or_unicode_positions() {
        let md = format!("{}**知识**库🍎", "中文".repeat(28));
        assert!(index_text(&md, "").contains("知识库"));
        let (snippet, offset) = excerpt(&md, &["知识库".into()]).unwrap();
        assert!(offset > 0);
        assert!(snippet.contains("**知识**库"));
        assert_eq!(snippet, md.chars().skip(offset).collect::<String>());
    }
}
