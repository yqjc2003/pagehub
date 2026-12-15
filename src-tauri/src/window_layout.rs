pub fn show_main_window(window: tauri::WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    {
        use tauri::{PhysicalPosition, PhysicalSize};
        if let Ok(Some(monitor)) = window
            .current_monitor()
            .or_else(|_| window.primary_monitor())
        {
            let area = monitor.work_area();
            let size = PhysicalSize::new(1320.min(area.size.width), 760.min(area.size.height));
            // Use physical pixels for both the viewport and its initial window bounds.
            let min = PhysicalSize::new(680.min(size.width), 480.min(size.height));
            let position = PhysicalPosition::new(
                area.position.x + ((area.size.width - size.width) / 2) as i32,
                area.position.y + ((area.size.height - size.height) / 2) as i32,
            );
            let _ = window.set_min_size(Some(min));
            let _ = window.set_size(size);
            let _ = window.set_position(position);
        }
        let shown_window = window.clone();
        if window
            .with_webview(move |webview| {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    ICoreWebView2Controller3, COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS,
                };
                use windows::core::Interface;
                let controller = webview.controller();
                // WebView2 owns DPI detection; disable it so moving between monitors
                // keeps one CSS pixel equal to one physical pixel.
                let result = unsafe {
                    controller
                        .cast::<ICoreWebView2Controller3>()
                        .and_then(|controller3| {
                            controller3.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
                            controller3.SetShouldDetectMonitorScaleChanges(false)?;
                            controller3.SetRasterizationScale(1.0)?;
                            controller.SetZoomFactor(1.0)
                        })
                };
                if let Err(error) = result {
                    eprintln!("Could not lock PageHub UI scale: {error}");
                }
                let _ = shown_window.show();
            })
            .is_ok()
        {
            return Ok(());
        }
    }
    window.show()
}
