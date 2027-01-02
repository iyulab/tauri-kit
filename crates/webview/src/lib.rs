//! The web view runtime under a desktop app's window.
//!
//! On Windows the window is drawn by Microsoft Edge WebView2, which is installed apart from the
//! app. Two things every app that draws its window with it ends up doing:
//!
//! - **Say so when the runtime is missing.** When no runtime can be found, the window cannot open
//!   and the framework stops with a message of its own, in English. [`runtime`] looks first — by
//!   asking the runtime's own loader, which finds the files, not merely a registration that can
//!   outlive them — and [`alert`] shows the app's own message, in the person's language, before any
//!   window exists. The words are the app's; this crate only knows how to ask and how to show.
//! - **Keep form entries out of the web view's profile.** A web view remembers what is typed into
//!   forms, for autofill, in its own profile folder — outside whatever the app keeps its data in,
//!   and outside its encryption. With autofill turned off on the window (`general_autofill_enabled(false)`
//!   on a Tauri window builder), [`forget_form_entries`] clears what an earlier version may have
//!   remembered, and [`remove_profile_snapshots`] removes the copies of the profile the runtime takes
//!   when it updates itself, which would carry those entries along.
//!
//! ```no_run
//! use tauri_kit_webview::{alert, runtime, Runtime};
//!
//! if let Runtime::Missing = runtime() {
//!     alert("The window cannot open", "Install the Microsoft Edge WebView2 Runtime, then start the app again.");
//!     std::process::exit(1);
//! }
//! ```
//!
//! A third is for test runs of a debug build:
//!
//! - **Open the debugging port a test run asks for.** A test harness passes the port in
//!   `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`, but current runtimes do not apply that variable to an
//!   app that passes browser arguments of its own — and a Tauri app always does, its web view library
//!   passes defaults. [`forwarded_browser_arguments`] gives the window those arguments itself, in a
//!   debug build only — or, with the `automation` feature, in a packaged build made for probes.
//!
//! A fourth is for windows that show content the app does not trust:
//!
//! - **Keep the window on its own origins.** [`NavigationLock`] names the origins a window may show,
//!   and `lock_navigation` holds a WebView2 window to it — navigations, frames, redirects, new
//!   windows and external schemes, with the document request stopped before it leaves. See the
//!   [`lock`] module for what it does not cover.
//!
//! A fifth is for windows whose page draws the title bar:
//!
//! - **Keep Snap Layouts on the page's maximize button.** [`caption::MaximizeButton`] places an input-sink window over the
//!   button so Windows 11 shows its window-snapping flyout there, as it does over a system caption.
//!
//! A sixth is for pages that keep HTML5 drag and drop and also take files from other apps:
//!
//! - **Say where dropped files are.** A page gets dropped `File` objects but never their location;
//!   [`drop::receive_dropped_files`] reads the location of each file the page posts back in a message
//!   (WebView2's own way), without taking drag and drop away from the page as a framework's drop
//!   handler does on Windows. On macOS, [`drop::drag_pasteboard_paths`] answers the same from the
//!   system's drag pasteboard for the names of the files the page received.
//!
//! A seventh is for apps that act on what the person selected in a page:
//!
//! - **Items of the app's own in the context menu** for selected text, a link and the page. [`context_menu::add_item`]
//!   extends the web view's own menu (WebView2's `ContextMenuRequested`, a macOS web view's `willOpenMenu:withEvent:`) instead
//!   of a page replacing it and losing copy, paste and the platform's other entries, and hands the app the text or the link.
//!
//! An eighth is for apps that start through a launcher or run from where an updater put them:
//!
//! - **Pin the app, not the process.** [`taskbar::set_taskbar_identity`] gives the window its AppUserModelID and the command a
//!   taskbar pin of it starts, so a pin starts the app as its shortcuts do instead of the versioned file that drew the window.
//!
//! A ninth is for apps that write reports:
//!
//! - **Print a page to a PDF file, with no dialog.** [`pdf::print_to_pdf`] prints the window's document, or HTML the app
//!   hands over, with the page size, orientation, margins and backgrounds the app asks for — after the page has loaded and
//!   its fonts are in (WebView2).
//!
//! A tenth is for windows that would otherwise sit blank or frozen when the web view's own processes fail:
//!
//! - **Say when a web view process failed.** [`failure::watch`] reports WebView2's `ProcessFailed` as closed values —
//!   which process, why, the exit code — and [`failure::reload`] restarts a page whose render process ended; what the app
//!   tells the person, reports or retries stays the app's.
//!
//! An eleventh is for windows that show web pages:
//!
//! - **Open the windows a page asks for as a browser does.** [`popup::opening`] refuses what the person did not ask for,
//!   keeps `window.opener` for a sized window (sign-in and payment pages hand their result back through it) and leaves
//!   the rest to the app; [`popup::close_window_on_script_close`] closes such a window when its page closes itself.
//!   Who asked comes from WebView2's `IsUserInitiated` ([`popup`] says how on each platform).
//! - **Let the person point at a part of the page.** [`pick::start`] highlights what is under the pointer and hands over
//!   the element picked — markup, text, a selector, its box, a few styles — with nothing put into the page.
//! - **Give a page's full screen the whole window.** [`fullscreen::watch`] says when the page enters and leaves full
//!   screen, so an app whose web view is one part of the window can give it the rest.
//! - **Keep the app's keys the app's.** [`keys::intercept`] sees each key press before the page does; a key the app
//!   takes never reaches the page.
//! - **Give a page the app's own recordings and pictures.** `media::answer` (feature `media`) is the body of a custom URI
//!   scheme that hands out files the app registered, by an id and in ranges, never by a path.
//! - **Decide what a page may ask the person for.** [`permission::guard`] hands the app each request for the camera, the
//!   microphone and the rest before the web view prompts; [`permission::reset`] makes the web view ask again after a block.
//!
//! # Showing a page the app does not trust
//!
//! A web view of the app's window that shows a page someone else wrote — a site, a generated app, a document — is put
//! together from the pieces above and two settings that are the app's own, since this crate does not depend on the
//! framework:
//!
//! 1. **No command reaches it.** In Tauri, give the web view a label that no capability file lists (under `windows` or
//!    `webviews`), and do not list the page's origin under any capability's `remote.urls`. Every command the page
//!    invokes — the app's and every plugin's — is then refused. Add no initialization script to it. A test should prove
//!    it: from the page, `window.__TAURI_INTERNALS__.invoke(…)` of a command the app has must be rejected.
//! 2. **It stays on its origin.** Build it on an allowed address, lock it ([`lock_navigation`] on Windows,
//!    [`NavigationLock::decide`] in the builder's navigation handler elsewhere), then navigate to the content.
//! 3. **Windows it opens are decided, not taken.** Feed each request to [`popup::opening`]; open
//!    [`popup::Opening::Elsewhere`] where the app opens addresses (or ask first).
//! 4. **Nothing it types is kept.** Turn autofill off on the builder and call [`forget_form_entries`].
//! 5. **The app's keys and the person's pointing stay out of its reach**: [`keys::intercept`], [`pick`].
//! 6. **It can fail alone.** [`failure::watch`] reports an ended render process (Windows) and [`failure::reload`]
//!    brings it back; the app's own web view is not affected.
//! 7. **It asks the person for nothing in the app's name.** [`permission::guard`] with [`permission::Answer::Refuse`]
//!    for every request (Windows).
//!
//! What this does not stop: a page can still send data out without navigating (images, `fetch`, beacons, WebSocket,
//! WebRTC). That is the response's Content-Security-Policy's to stop — see [`lock`].
//!
//! On macOS and Linux the system web view is part of the operating system: [`runtime`] answers
//! [`Runtime::System`] and there is no profile to clear.

pub mod caption;
pub mod context_menu;
pub mod drop;
pub mod failure;
pub mod fullscreen;
pub mod keys;
pub mod lock;
#[cfg(feature = "media")]
pub mod media;
pub mod pdf;
pub mod permission;
pub mod pick;
pub mod popup;
pub mod taskbar;

#[cfg(windows)]
pub use lock::lock_navigation;
pub use lock::{
    web_address, Attempt, Decision, Enforced, Kind, NavigationLock, Origin, OriginError, Reason,
};

use std::io;
use std::path::{Path, PathBuf};

/// The web view runtime this computer offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runtime {
    /// A WebView2 runtime whose files are on disk, with its version.
    Installed(String),
    /// No WebView2 runtime that can start — none installed, or one registered without its files.
    Missing,
    /// The operating system's own web view (macOS, Linux), which is always there.
    System,
}

/// Which web view runtime this computer offers, asked of the runtime's loader.
#[cfg(windows)]
pub fn runtime() -> Runtime {
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    use windows_core::{PCWSTR, PWSTR};

    let mut version = PWSTR::null();
    // SAFETY: a null folder asks for the installed runtime; on success the loader hands over a
    // string that `take_pwstr` frees.
    match unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) } {
        Ok(()) if !version.is_null() => Runtime::Installed(webview2_com::take_pwstr(version)),
        _ => Runtime::Missing,
    }
}

/// Which web view runtime this computer offers: the system's own.
#[cfg(not(windows))]
pub fn runtime() -> Runtime {
    Runtime::System
}

/// Shows a message before any window exists and waits for the person to close it: a message box
/// on Windows, standard error elsewhere.
#[cfg(windows)]
pub fn alert(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let (title, body) = (wide(title), wide(body));
    // SAFETY: both strings are NUL-terminated and outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Shows a message before any window exists and waits for the person to close it: a modal alert,
/// brought to the front, when called on the main thread (where an app's setup runs); the text also
/// goes to standard error, which is all there is when called from another thread.
#[cfg(target_os = "macos")]
pub fn alert(title: &str, body: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;
    eprintln!("{title}\n\n{body}");
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // An app started from the Finder may not be frontmost yet; an alert behind other windows is
    // one nobody reads.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Critical);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(body));
    alert.runModal();
}

/// Shows a message before any window exists: standard error, where there is no message box to
/// show it in without a window toolkit.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn alert(title: &str, body: &str) {
    eprintln!("{title}\n\n{body}");
}

/// Where WebView2 keeps the copies of a profile it takes when the runtime updates itself, under
/// the folder the app gives the web view for its data (for a Tauri app, its local app data folder).
pub fn profile_snapshots(data_dir: &Path) -> PathBuf {
    data_dir.join("EBWebView").join("Snapshots")
}

/// Removes the copies of the web view profile the runtime keeps from before its updates. They exist
/// only to roll the runtime back and are taken again from the current profile; a copy taken before
/// autofill was turned off still holds the entries typed into it. Call it before the web view opens.
/// Nothing to remove is not an error.
pub fn remove_profile_snapshots(data_dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(profile_snapshots(data_dir)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Clears the form entries and saved passwords the web view's profile remembered — what an
/// earlier version of the app let it keep before autofill was turned off. The clearing finishes in
/// the background.
///
/// For a Tauri window: `window.with_webview(|w| { let _ = forget_form_entries(&w.controller()); })`.
#[cfg(windows)]
pub fn forget_form_entries(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
) -> windows_core::Result<()> {
    use webview2_com::ClearBrowsingDataCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Profile2, ICoreWebView2_13, COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL,
        COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE,
    };
    use windows_core::Interface;

    // SAFETY: COM calls on the controller the caller holds, on the thread the web view lives on
    // (`with_webview` runs its closure there).
    unsafe {
        let profile = controller
            .CoreWebView2()?
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile2>()?;
        profile.ClearBrowsingData(
            COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL
                | COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE,
            &ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(()))),
        )
    }
}

/// The environment variable WebView2 reads extra browser arguments from — where test harnesses put
/// the debugging port they want the window to open.
pub const ADDITIONAL_BROWSER_ARGUMENTS_VAR: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";

/// The browser arguments to give a window of a **debug build**: `base` followed by what
/// [`ADDITIONAL_BROWSER_ARGUMENTS_VAR`] holds — or `None` when the variable is unset or empty, and
/// always in a release build, so an installed app never opens a debugging port because of a variable.
///
/// Built with the `automation` feature, a release build forwards them too — for a packaged build made
/// for probes or captures, which have to reach every web view of the window: give child web views the same arguments,
/// so they share the window's browser process and with it the debugging port (WebView2 refuses a
/// second set of arguments for the same profile folder). Never enable it in a build shipped to people:
/// anyone who can set the variable could then drive the app.
///
/// Current WebView2 runtimes do not apply the variable to an app that passes browser arguments of its
/// own, and a Tauri app always does. Giving the window arguments, though, replaces the ones its web
/// view library passes by default, so `base` repeats them — for a Tauri app on wry,
/// `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection`, and
/// `--autoplay-policy=no-user-gesture-required` while autoplay is on.
///
/// For a Tauri window declared with `"create": false` and opened in `setup`:
///
/// ```ignore
/// let mut window = declared.clone();
/// if let Some(arguments) = tauri_kit_webview::forwarded_browser_arguments(DEFAULT_ARGUMENTS) {
///     window.additional_browser_args = Some(arguments);
/// }
/// tauri::WebviewWindowBuilder::from_config(app.handle(), &window)?.build()?;
/// ```
///
/// "Debug build" is this crate's: a dependency is built with the profile of the app that uses it.
pub fn forwarded_browser_arguments(base: &str) -> Option<String> {
    if !cfg!(debug_assertions) && !cfg!(feature = "automation") {
        return None;
    }
    forward(
        base,
        std::env::var(ADDITIONAL_BROWSER_ARGUMENTS_VAR)
            .ok()
            .as_deref(),
    )
}

fn forward(base: &str, extra: Option<&str>) -> Option<String> {
    let extra = extra.map(str::trim).filter(|extra| !extra.is_empty())?;
    let base = base.trim();
    Some(if base.is_empty() {
        extra.to_string()
    } else {
        format!("{base} {extra}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_follows_the_arguments_the_window_would_otherwise_get() {
        assert_eq!(
            forward("--disable-features=A", Some("--remote-debugging-port=9222")).as_deref(),
            Some("--disable-features=A --remote-debugging-port=9222")
        );
        assert_eq!(
            forward("  ", Some(" --remote-debugging-port=9222 ")).as_deref(),
            Some("--remote-debugging-port=9222")
        );
    }

    #[test]
    fn without_the_variable_the_window_keeps_its_own_arguments() {
        assert_eq!(forward("--disable-features=A", None), None);
        assert_eq!(forward("--disable-features=A", Some("   ")), None);
    }

    #[test]
    fn profile_snapshots_are_removed_and_the_rest_of_the_profile_kept() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = profile_snapshots(dir.path())
            .join("1.0.0.0")
            .join("Default");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(
            snapshot.join("Web Data"),
            "an entry typed into an earlier version",
        )
        .unwrap();
        let profile = dir.path().join("EBWebView").join("Default");
        std::fs::create_dir_all(&profile).unwrap();

        remove_profile_snapshots(dir.path()).unwrap();
        assert!(!profile_snapshots(dir.path()).exists());
        assert!(profile.exists(), "the profile itself stays");
    }

    #[test]
    fn no_snapshots_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        remove_profile_snapshots(dir.path()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn an_installed_runtime_reports_its_version() {
        // Every Windows machine these tests run on has the runtime (it ships with Windows 11 and
        // with the hosted runners).
        match runtime() {
            Runtime::Installed(version) => assert!(version.split('.').count() >= 3, "{version}"),
            other => panic!("expected an installed runtime, got {other:?}"),
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_use_the_system_web_view() {
        assert_eq!(runtime(), Runtime::System);
    }
}
