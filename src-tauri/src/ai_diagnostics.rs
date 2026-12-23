use serde_json::Value;
use tauri::Emitter;

pub fn emit(app: Option<&tauri::AppHandle>, payload: Value) {
    if let Some(app) = app {
        let _ = app.emit_to("main", "ai-call-trace", payload);
    }
}

pub fn provider_error_category(body: &str) -> &'static str {
    let text = body.to_ascii_lowercase();
    if text.contains("context length") || text.contains("context window") || text.contains("too many tokens") { "context_limit" }
    else if text.contains("model") && (text.contains("not found") || text.contains("does not exist")) { "model_not_found" }
    else if text.contains("memory") || text.contains("out of memory") { "insufficient_memory" }
    else if text.contains("unsupported") || text.contains("not supported") { "unsupported_request" }
    else if text.contains("json") || text.contains("format") { "invalid_format" }
    else if text.contains("auth") || text.contains("api key") { "authentication" }
    else { "other" }
}

pub fn finish_reason(value: Option<&str>) -> &'static str {
    match value { Some("stop") => "stop", Some("length") => "length", Some("content_filter") => "content_filter", Some("tool_calls") => "tool_calls", None => "missing", _ => "other" }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classifies_without_returning_raw_provider_content() {
        assert_eq!(provider_error_category("model xyz not found; secret"), "model_not_found");
        assert_eq!(provider_error_category("context length too long"), "context_limit");
        assert_eq!(provider_error_category("private content or key"), "other");
        assert_eq!(finish_reason(Some("private content")), "other");
    }
}
