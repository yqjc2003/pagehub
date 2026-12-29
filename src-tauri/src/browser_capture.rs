use serde::Deserialize;
use std::time::{Duration, Instant};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

use rmcp::schemars;

#[derive(Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct Page {
    pub title: String,
    pub html: String,
    pub url: String,
    pub text: String,
    pub metadata: String,
    // Extension project captures carry Markdown, or an empty string with rendered README HTML.
    pub readme: Option<String>,
    #[serde(default, rename = "selectedElement")]
    pub selected_element: bool,
    #[serde(default)]
    pub incomplete: bool,
}

impl Page {
    pub fn validate_size(&self) -> Result<(), String> {
        if self.html.len() > 2 * 1024 * 1024 || self.metadata.len() > 384_000 || self.text.len() > 24_000 {
            return Err("页面内容超过大小限制".into());
        }
        if self.readme.as_ref().is_some_and(|s| s.len() > 2 * 1024 * 1024) {
            return Err("README 超过 2 MB".into());
        }
        Ok(())
    }
}

pub enum Capture {
    Page(Page),
    Deleted,
}

struct CaptureWindow(tauri::WebviewWindow);
impl Drop for CaptureWindow {
    fn drop(&mut self) {
        let _ = self.0.destroy();
    }
}

/// Remote pages receive no app capabilities. Read DOM through native evaluation,
/// never by granting a remote origin permission to invoke local commands.
pub async fn capture(
    app: &tauri::AppHandle,
    raw_url: &str,
    access: crate::analysis::Access,
) -> Result<Capture, String> {
    let background = access == crate::analysis::Access::Background;
    let url = url::Url::parse(raw_url).map_err(|_| "网址无效")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("浏览器仅支持 HTTP 或 HTTPS 网址".into());
    }
    let window = WebviewWindowBuilder::new(
        app,
        format!("capture-{}", uuid::Uuid::new_v4()),
        WebviewUrl::External(url.clone()),
    )
    .title("网页收录 · 正在后台加载网页")
    .visible(false)
    .focused(false)
    .inner_size(1050.0, 760.0)
    .data_directory(crate::data_dir(app)?.join("capture-browser"))
    .on_navigation(|url| matches!(url.scheme(), "http" | "https"))
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
    .on_download(|_, _| false)
    .build()
    .map_err(|error| format!("无法打开收录浏览器：{error}"))?;
    let window = CaptureWindow(window);
    let started = Instant::now();
    let mut deadline = started + Duration::from_secs(if background { 35 } else { 120 });
    let mut previous = String::new();
    let mut stable = 0;
    let mut scroll_steps = 0;
    let mut last_state = String::new();
    let mut verification_since = None;
    let mut revealed = false;
    let mut needs_return = false;
    let mut returned = false;
    loop {
        let scrolling = last_state == "scrolling";
        tokio::time::sleep(Duration::from_millis(if scrolling { 150 } else { 1000 })).await;
        if app.get_webview_window(window.0.label()).is_none() {
            return Err("已关闭收录浏览器，原有内容未更改。".into());
        }
        if scroll_steps >= 180 || (scrolling && Instant::now() >= deadline) {
            return Err("网页正文持续加载，未能滚动到文章末尾。原有内容未更改。".into());
        }
        if Instant::now() >= deadline {
            return Err("网页读取超时，未获取到可读取的正文".into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = std::sync::Mutex::new(Some(tx));
        window
            .0
            .eval_with_callback(include_str!("browser_capture.js"), move |value| {
                if let Ok(mut sender) = tx.lock() {
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(value);
                    }
                }
            })
            .map_err(|error| format!("无法读取浏览器页面：{error}"))?;
        let Ok(Ok(value)) = tokio::time::timeout(Duration::from_secs(5), rx).await else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&value) else {
            continue;
        };
        if let Some(error) = value["error"].as_str() {
            return Err(error.into());
        }
        let state = value["state"].as_str().unwrap_or("extracting");
        if state == "deleted" {
            return Ok(Capture::Deleted);
        }
        if state == "scrolling" {
            scroll_steps += 1;
        }
        if matches!(state, "verification" | "waiting") {
            needs_return |= state == "verification";
            let since = verification_since.get_or_insert_with(Instant::now);
            // Brief automatic checks can complete without interrupting reading.
            // Reveal only when the page continues to require user interaction.
            let delay = if state == "verification" { 3 } else { 12 };
            if !revealed && since.elapsed() >= Duration::from_secs(delay) {
                if background {
                    return Err("网页访问受限：需要登录、验证或正文未加载".into());
                }
                window
                    .0
                    .show()
                    .map_err(|error| format!("无法显示网页验证窗口：{error}"))?;
                let _ = window.0.set_focus();
                if value["xLogin"] == true && crate::content_kind::x_status_id(&url).is_some() {
                    let login = url::Url::parse("https://x.com/i/flow/login").unwrap();
                    window
                        .0
                        .navigate(login)
                        .map_err(|e| format!("无法打开登录页：{e}"))?;
                }
                revealed = true;
                deadline = Instant::now() + Duration::from_secs(600);
                needs_return = true;
            }
        } else {
            verification_since = None;
        }
        if revealed || state != last_state {
            let description = match state {
                "loading" => "正在加载网页",
                "verification" => "请完成网页中的登录或验证，随后自动提取",
                "waiting" => "等待正文，如需登录请在此窗口完成",
                "scrolling" => "正在滚动加载网页正文",
                _ => "正在提取正文，完成后自动关闭",
            };
            let origin = window
                .0
                .url()
                .map(|u| u.origin().ascii_serialization())
                .unwrap_or_default();
            let _ = window
                .0
                .set_title(&format!("{origin} · 网页收录 · {description}"));
            last_state = state.to_string();
        }
        let Ok(page) = serde_json::from_value::<Page>(value) else {
            previous.clear();
            stable = 0;
            continue;
        };
        let current = url::Url::parse(&page.url).map_err(|_| "网页地址无效")?;
        if !matches_target(&url, &current, needs_return) {
            // Login can end on a feed. Reopen the original URL once in the same session.
            if background || returned {
                return Err("登录后未返回目标网页，请重新解析原链接".into());
            }
            window
                .0
                .navigate(url.clone())
                .map_err(|e| format!("无法返回目标网页：{e}"))?;
            returned = true;
            previous.clear();
            stable = 0;
            continue;
        }
        if page.html.len() > 2 * 1024 * 1024 {
            return Err("浏览器正文超过 2 MB".into());
        }
        // X updates attributes and relative timestamps while the post is already readable.
        let content = if crate::content_kind::x_status_id(&current).is_some() {
            &page.text
        } else {
            &page.html
        };
        let fingerprint = format!("{}\n{}\n{}\n{}", page.url, page.title, page.incomplete, content);
        if fingerprint == previous {
            stable += 1;
        } else {
            stable = 0;
            previous = fingerprint;
        }
        // Wait for three matching snapshots, rather than collecting the app shell
        // immediately when the first load event fires.
        if stable >= 2 && started.elapsed() >= Duration::from_secs(5) {
            return Ok(Capture::Page(page));
        }
    }
}

fn matches_target(target: &url::Url, current: &url::Url, after_login: bool) -> bool {
    use crate::content_kind::x_status_id;
    if let Some(id) = x_status_id(target) {
        return x_status_id(current) == Some(id);
    }
    !after_login
        || (target.host_str() == current.host_str()
            && target.path().trim_end_matches('/') == current.path().trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    #[test]
    fn only_accepts_the_requested_post_across_login_redirects() {
        let target = Url::parse("https://twitter.com/name/status/123").unwrap();
        for path in ["home", "i/flow/login", "name/status/456"] {
            let other = Url::parse(&format!("https://x.com/{path}")).unwrap();
            assert!(!matches_target(&target, &other, false));
        }
        let post = Url::parse("https://x.com/name/status/123?s=20").unwrap();
        assert!(matches_target(&target, &post, true));
    }

    #[test]
    fn prevents_capturing_a_dashboard_after_login() {
        let target = Url::parse("https://example.org/article/1").unwrap();
        let home = Url::parse("https://example.org/").unwrap();
        assert!(!matches_target(&target, &home, true));
        assert!(matches_target(&target, &target, true));
    }
}
