//! Asks a web view for the camera and the microphone, and checks who answers:
//! `cargo run -p tauri-kit-webview --example permission`. Windows only; it needs the WebView2 runtime and a desktop
//! session (a window is shown for a moment). No device is opened: what would be granted is stopped on the track.
//!
//! The run, in a profile of its own: a page asks for the camera (the guard refuses it), then for the microphone (the
//! guard leaves it to the web view, whose profile holds a block: it fails without a prompt), then the block is reset and
//! the profile must hold no decision for the page. Exit code 0 when all of that happened, 1 when a step did not, 2 after 30 s.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use tauri_kit_webview::permission::{guard, reset, Answer, Kind, Request};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Profile4,
        ICoreWebView2_13, ICoreWebView2_3, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    use webview2_com::{
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler,
        GetNonDefaultPermissionSettingsCompletedHandler, NavigationCompletedEventHandler,
        SetPermissionStateCompletedHandler, WebMessageReceivedEventHandler,
    };
    use windows::core::{Interface, HSTRING, PWSTR};
    use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, ShowWindow, CW_USEDEFAULT, SW_SHOW,
        WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    /// What the page's `getUserMedia` came to: `ok`, or the name of the error.
    unsafe fn ask(
        core: &ICoreWebView2,
        constraints: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let (tx, rx) = mpsc::channel();
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            let mut text = PWSTR::null();
            if let Some(args) = args {
                args.TryGetWebMessageAsString(&mut text)?;
            }
            let _ = tx.send(webview2_com::take_pwstr(text));
            Ok(())
        }));
        let mut token = 0i64;
        core.add_WebMessageReceived(&handler, &mut token)?;
        core.ExecuteScript(
            &HSTRING::from(format!(
                "navigator.mediaDevices.getUserMedia({constraints}).then(s => {{ s.getTracks().forEach(t => t.stop()); return 'ok' }}, e => e.name).then(r => chrome.webview.postMessage(r))"
            )),
            None,
        )?;
        let answer = webview2_com::wait_with_pump(rx)?;
        core.remove_WebMessageReceived(token)?;
        Ok(answer)
    }

    /// How many decisions the profile holds.
    unsafe fn decisions(
        profile: &ICoreWebView2Profile4,
    ) -> Result<u32, Box<dyn std::error::Error>> {
        let (tx, rx) = mpsc::channel();
        profile.GetNonDefaultPermissionSettings(
            &GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
                move |result, view| {
                    result?;
                    let mut count = 0u32;
                    if let Some(view) = view {
                        view.Count(&mut count)?;
                    }
                    let _ = tx.send(count);
                    Ok(())
                },
            )),
        )?;
        Ok(webview2_com::wait_with_pump(rx)?)
    }

    fn expect<T: PartialEq + std::fmt::Debug>(what: &str, got: T, want: T) -> Result<(), String> {
        println!("{what}: {got:?}");
        (got == want)
            .then_some(())
            .ok_or_else(|| format!("{what}: expected {want:?}"))
    }

    let folder = tempfile::tempdir()?;
    std::fs::write(
        folder.path().join("page.html"),
        "<!doctype html><title>permission</title>",
    )?;
    let profile = HSTRING::from(folder.path().join("profile").as_os_str());

    // A run that is never told anything must not hang the person who started it.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(30));
        eprintln!("the run did not end within 30 s");
        std::process::exit(2);
    });

    // SAFETY: plain Win32 and COM set-up calls on this thread, which owns the window and pumps it.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let class: Vec<u16> = "permission_example\0".encode_utf16().collect();
        let instance = GetModuleHandleW(std::ptr::null());
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        });
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            640,
            480,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        ShowWindow(window, SW_SHOW);
        let window = HWND(window);

        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                CreateCoreWebView2EnvironmentWithOptions(
                    windows::core::PCWSTR::null(),
                    &profile,
                    None,
                    &handler,
                )
                .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |status, environment| {
                status?;
                let _ = tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        )?;
        let environment = rx.recv()??;

        let (tx, rx) = mpsc::channel();
        let for_controller = environment.clone();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                for_controller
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
        controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 640,
            bottom: 480,
        })?;
        let core = controller.CoreWebView2()?;

        // getUserMedia exists only on a secure origin, which a folder served under a host name is.
        core.cast::<ICoreWebView2_3>()?
            .SetVirtualHostNameToFolderMapping(
                &HSTRING::from("permission.example"),
                &HSTRING::from(folder.path().as_os_str()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
            )?;
        let (loaded_tx, loaded_rx) = mpsc::channel();
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
            let _ = loaded_tx.send(());
            Ok(())
        }));
        let mut token = 0i64;
        core.add_NavigationCompleted(&handler, &mut token)?;

        let seen = Rc::new(RefCell::new(Vec::<Request>::new()));
        let log = seen.clone();
        guard(&controller, move |request| {
            log.borrow_mut().push(request.clone());
            match request.kind {
                Kind::Microphone => Answer::Ask,
                _ => Answer::Refuse,
            }
        })?;
        core.Navigate(&HSTRING::from("https://permission.example/page.html"))?;
        webview2_com::wait_with_pump(loaded_rx)?;

        expect(
            "the camera",
            ask(&core, "{ video: true }")?,
            "NotAllowedError".to_owned(),
        )?;
        expect(
            "seen by the guard",
            seen.borrow().iter().map(|r| r.kind).collect(),
            vec![Kind::Camera],
        )?;
        expect(
            "its address",
            seen.borrow()[0].address.clone(),
            "https://permission.example/".to_owned(),
        )?;

        let profile = core
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile4>()?;
        expect("kept after the refusal", decisions(&profile)?, 0)?;

        // The person's «Block», as the profile keeps it.
        let (tx, rx) = mpsc::channel();
        profile.SetPermissionState(
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
            &HSTRING::from("https://permission.example"),
            COREWEBVIEW2_PERMISSION_STATE_DENY,
            &SetPermissionStateCompletedHandler::create(Box::new(move |result| {
                let _ = tx.send(result);
                Ok(())
            })),
        )?;
        webview2_com::wait_with_pump(rx)??;
        expect(
            "the blocked microphone",
            ask(&core, "{ audio: true }")?,
            "NotAllowedError".to_owned(),
        )?;
        expect("kept after the block", decisions(&profile)?, 1)?;

        let (tx, rx) = mpsc::channel();
        reset(
            &controller,
            Kind::Microphone,
            "https://permission.example",
            move |result| {
                let _ = tx.send(result);
            },
        )?;
        webview2_com::wait_with_pump(rx)??;
        expect("kept after the reset", decisions(&profile)?, 0)?;
        controller.Close()?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("a page's permission requests are answered through WebView2 (Windows) only");
}
