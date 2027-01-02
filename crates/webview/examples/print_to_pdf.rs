//! Prints a small report to a PDF file through a hidden window, the way an app prints from a window
//! it made for printing: `cargo run -p tauri-kit-webview --example print_to_pdf [<out.pdf>]`.
//! Windows (it needs the WebView2 runtime) and macOS; both need a desktop session.
//!
//! With `--close-early` the window is closed right after the print starts, and the run checks that
//! the outcome is `PdfError::Abandoned`, once: `... --example print_to_pdf -- --close-early`.
//!
//! With `--height <px>` the page is one block of that height, and the run says how many sheets it took: an A4 sheet
//! with 0.4 in margins holds 1045 CSS pixels at 96 to the inch, so 1040 is one sheet and 1050 is two, on either system.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc;
    use tauri_kit_webview::pdf::{print_to_pdf, PdfSettings, Source};
    use webview2_com::{
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler,
        Microsoft::Web::WebView2::Win32::CreateCoreWebView2Environment,
    };
    use windows::Win32::Foundation::{E_POINTER, HWND};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, CW_USEDEFAULT, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    let close_early = std::env::args_os().any(|a| a == "--close-early");
    let out = out_file();

    // SAFETY: plain Win32 and COM set-up calls on this thread, which owns the window and pumps it.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let class: Vec<u16> = "print_to_pdf_example\0".encode_utf16().collect();
        let instance = GetModuleHandleW(std::ptr::null());
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        });
        // Never shown: the report window is hidden, as an app's printing window is.
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            794,
            1123,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        let window = HWND(window);

        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(|handler| {
                CreateCoreWebView2Environment(&handler).map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |status, environment| {
                status?;
                let _ = tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        )?;
        let environment = rx.recv()??;

        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                environment
                    .CreateCoreWebView2Controller(window, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |status, controller| {
                status?;
                let _ = tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        )?;
        let controller = rx.recv()??;

        let started = std::time::Instant::now();
        let (tx, rx) = mpsc::channel();
        print_to_pdf(
            &controller,
            Source::Html(page()),
            &PdfSettings::a4(),
            &out,
            move |outcome| {
                let _ = tx.send(outcome);
            },
        )?;
        if close_early {
            // The window an app closes while its report prints: the web view lets go of the work.
            controller.Close()?;
            let outcome = webview2_com::wait_with_pump(rx)?;
            // The callback is an `FnOnce`: whatever it reports is the one outcome.
            return match outcome {
                Err(tauri_kit_webview::pdf::PdfError::Abandoned) => {
                    println!("closed early: Abandoned, once");
                    Ok(())
                }
                other => Err(format!("closed early: expected Abandoned, got {other:?}").into()),
            };
        }
        webview2_com::wait_with_pump(rx)??;

        let bytes = std::fs::read(&out)?;
        if !bytes.starts_with(b"%PDF-") {
            return Err(format!("{} is not a PDF", out.display()).into());
        }
        println!(
            "wrote {} ({} bytes, {} sheets) in {} ms",
            out.display(),
            bytes.len(),
            sheets(&bytes),
            started.elapsed().as_millis()
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
    use tauri_kit_webview::pdf::{print_to_pdf, PdfError, PdfSettings, Source};

    let close_early = std::env::args_os().any(|a| a == "--close-early");
    let out = out_file();
    let mtm = MainThreadMarker::new().ok_or("the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(794.0, 1123.0));
    // Never shown: the report window is hidden, as an app's printing window is.
    // SAFETY: a window and a web view made and used on the main thread.
    let (window, web_view) = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        let web_view = WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            frame,
            &WKWebViewConfiguration::new(mtm),
        );
        window.setContentView(Some(&web_view));
        (window, web_view)
    };

    let started = std::time::Instant::now();
    let shown = out.clone();
    print_to_pdf(
        &web_view,
        Source::Html(page()),
        &PdfSettings::a4(),
        &out,
        move |outcome| {
            let ms = started.elapsed().as_millis();
            let on_main = MainThreadMarker::new().is_some();
            let written = std::fs::read(&shown).unwrap_or_default();
            let ok = match (&outcome, close_early) {
                // Found under the very name asked for: a file made through a URL gets a decomposed one.
                (Ok(()), false) => written.starts_with(b"%PDF-") && on_main && listed(&shown),
                (Err(PdfError::Abandoned), true) => true,
                _ => false,
            };
            println!(
                "{outcome:?} in {ms} ms, main thread: {on_main}, {} ({} bytes, {} sheets)",
                shown.display(),
                written.len(),
                sheets(&written)
            );
            std::process::exit(if ok { 0 } else { 1 });
        },
    )?;
    if close_early {
        // The window an app closes while its report prints.
        window.setContentView(None);
        window.close();
        drop(web_view);
    }
    app.run();
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("printing to PDF is implemented for Windows and macOS only");
}

/// Whether the folder lists `file` under exactly this name.
#[cfg(target_os = "macos")]
fn listed(file: &std::path::Path) -> bool {
    let folder = match file.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => std::path::Path::new("."),
    };
    std::fs::read_dir(folder).is_ok_and(|mut entries| {
        entries.any(|entry| entry.is_ok_and(|entry| Some(&*entry.file_name()) == file.file_name()))
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn out_file() -> std::path::PathBuf {
    let mut args = std::env::args_os().skip(1);
    let mut out = None;
    while let Some(arg) = args.next() {
        if arg == "--height" {
            args.next();
        } else if arg != "--close-early" && out.is_none() {
            out = Some(std::path::PathBuf::from(arg));
        }
    }
    let out = out.unwrap_or_else(|| std::env::temp_dir().join("print_to_pdf-example.pdf"));
    let _ = std::fs::remove_file(&out);
    out
}

/// What is printed: the report, or the one block `--height` asks for.
#[cfg(any(windows, target_os = "macos"))]
fn page() -> String {
    let height = std::env::args()
        .skip_while(|a| a != "--height")
        .nth(1)
        .and_then(|px| px.parse::<u32>().ok());
    match height {
        Some(px) => format!(
            "<!doctype html><meta charset=\"utf-8\"><style>body{{margin:0}}div{{height:{px}px;background:#e8f0fe}}</style><div></div>"
        ),
        None => report(),
    }
}

/// How many sheets a PDF has, counted by its page objects, which both systems write in the clear.
#[cfg(any(windows, target_os = "macos"))]
fn sheets(pdf: &[u8]) -> usize {
    let text = String::from_utf8_lossy(pdf).replace("/Type/", "/Type /");
    text.matches("/Type /Page").count() - text.matches("/Type /Pages").count()
}

/// A report with what printing has to survive: a `#` colour (a data URL would end the document
/// there), a background, text outside ASCII, and enough rows for a second page.
#[cfg(any(windows, target_os = "macos"))]
fn report() -> String {
    let rows: String = (1..=60)
        .map(|i| format!("<tr><td>{i}</td><td>Item {i} — Ünïcödé</td><td style=\"background:#e8f0fe\">{}</td></tr>", i * 7))
        .collect();
    format!(
        "<!doctype html><meta charset=\"utf-8\"><style>body{{font-family:sans-serif;color:#1a1a1a}}\
         h1{{background:#204080;color:#fff;padding:8px}}td{{border:1px solid #ccc;padding:4px}}</style>\
         <h1>Report</h1><table>{rows}</table>"
    )
}
