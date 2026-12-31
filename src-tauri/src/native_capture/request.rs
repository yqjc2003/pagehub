//! Decode the extension's three existing request shapes at the process
//! boundary, without initializing an application, database, or network client.

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub(super) enum Request {
    Inspiration {
        url: String,
        title: String,
        selection: String,
    },
    Page {
        url: String,
        page: Value,
    },
    Url {
        url: String,
    },
}

impl Request {
    pub(super) fn parse(mut value: Value) -> Result<Self, String> {
        let url = value
            .get("url")
            .and_then(Value::as_str)
            .ok_or("缺少网址")?
            .to_owned();
        if value.get("kind").and_then(Value::as_str) == Some("inspiration") {
            let selection = value
                .get("selection")
                .and_then(Value::as_str)
                .ok_or("缺少选中文字")?
                .to_owned();
            let title = value
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            return Ok(Self::Inspiration {
                url,
                title,
                selection,
            });
        }
        // Preserve the URL-only CLI and older integrations that omit `kind`
        // and either omit `page` or explicitly send a null page value.
        if let Some(page) = value.get_mut("page").filter(|value| !value.is_null()) {
            return Ok(Self::Page {
                url,
                page: page.take(),
            });
        }
        Ok(Self::Url { url })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const URL: &str = "https://example.org/article";

    #[test]
    fn url_only_capture_accepts_missing_and_null_page_fields() {
        for value in [json!({ "url": URL }), json!({ "url": URL, "page": null })] {
            assert_eq!(
                Request::parse(value).unwrap(),
                Request::Url { url: URL.into() }
            );
        }
    }

    #[test]
    fn browser_payload_is_retained_for_typed_page_validation() {
        let page = json!({ "title": "中文", "html": "<p>正文</p>" });
        assert_eq!(
            Request::parse(json!({ "url": URL, "page": page })).unwrap(),
            Request::Page {
                url: URL.into(),
                page
            }
        );
    }

    #[test]
    fn inspiration_uses_selected_text_and_never_falls_back_to_page_capture() {
        let page = json!({ "url": URL, "kind": "inspiration", "selection": "摘录", "page": {} });
        assert_eq!(
            Request::parse(page).unwrap(),
            Request::Inspiration {
                url: URL.into(),
                title: String::new(),
                selection: "摘录".into()
            }
        );
        assert_eq!(
            Request::parse(json!({ "url": URL, "kind": "inspiration", "page": {} })).unwrap_err(),
            "缺少选中文字"
        );
    }

    #[test]
    fn absent_or_non_string_url_returns_a_clear_protocol_error() {
        for value in [Value::Null, json!({ "url": 123 }), json!({})] {
            assert_eq!(Request::parse(value).unwrap_err(), "缺少网址");
        }
    }
}
