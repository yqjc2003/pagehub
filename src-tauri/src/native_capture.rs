use rmcp::handler::server::wrapper::Parameters;
use serde_json::{json, Value};
use std::io::Write;

mod framing;
mod request;

use framing::{read_message, write_message};
use request::Request;

pub fn is_native_executable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
        .is_some_and(|name| name == "pagehub-native")
}

pub fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let cli = args.get(1).is_some_and(|s| s == "save");
    let request = if cli {
        json!({"url": args.get(2).ok_or("用法：pagehub-native.exe save <HTTP(S) URL>")?})
    } else {
        match read_message(&mut std::io::stdin().lock()) {
            Ok(value) => value,
            Err(error) => {
                write_message(
                    &mut std::io::stdout().lock(),
                    &json!({"ok":false,"error":error}),
                )?;
                return Ok(());
            }
        }
    };
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let app = tauri::Builder::default()
        .build(context)
        .map_err(|e| e.to_string())?;
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        let mut process_queue = false;
        let result: Result<Value, String> = async {
            match Request::parse(request)? {
                Request::Inspiration {
                    url,
                    title,
                    selection,
                } => {
                    crate::save_browser_inspiration_in_db(
                        &crate::database(&handle)?,
                        &url,
                        &title,
                        &selection,
                    )?;
                    Ok(json!({"status":"created"}))
                }
                Request::Page { url, page } => {
                    let page =
                        serde_json::from_value(page).map_err(|e| format!("页面数据无效：{e}"))?;
                    let receipt =
                        crate::capture_queue::enqueue(&crate::database(&handle)?, &url, page)?;
                    process_queue = true;
                    Ok(receipt)
                }
                Request::Url { url } => {
                    let result = crate::local_mcp::LocalServer::new(handle.clone())
                        .pagehub_save(Parameters(crate::local_mcp::CaptureUrl { url, page: None }))
                        .await
                        .map_err(|e| e.message.to_string())?;
                    let value = serde_json::to_value(result).map_err(|e| e.to_string())?;
                    let content = value
                        .pointer("/content/0/text")
                        .and_then(Value::as_str)
                        .ok_or("收录结果无效")?;
                    serde_json::from_str(content).map_err(|e| format!("收录结果无效：{e}"))
                }
            }
        }
        .await;
        let response = match result {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        let success = response["ok"] == true;
        let written = if cli {
            writeln!(std::io::stdout().lock(), "{response}").map_err(|e| e.to_string())
        } else {
            write_message(&mut std::io::stdout().lock(), &response)
        };
        // Flush the receipt first. Keep the headless host alive for the worker
        // even when no desktop window is running.
        if process_queue {
            if let Some(worker) = crate::capture_queue::start(handle.clone()) {
                let _ = worker.await;
            }
        }
        handle.exit(if success && written.is_ok() { 0 } else { 1 });
    });
    app.run(|_, event| {
        if let tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
    Ok(())
}
