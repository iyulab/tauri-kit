//! What a page asks the platform for — the camera, the microphone, a location — and who answers.
//!
//! WebView2 raises `PermissionRequested` for each of these. With no handler it shows its own prompt, for any page the
//! window shows and for any kind of permission, so a page the app did not write can ask the person for their camera in
//! the app's name. [`guard`] puts the app in front of that prompt: each request arrives as a [`Request`] — what is asked
//! for and the address that asks — and the app's closure gives the [`Answer`]. What to compare it with is the app's:
//! the kinds it has a use for, the address of its own page (on the parsed address — a prefix test lets
//! `http://tauri.localhost.example` through), the window the guard is on.
//!
//! [`Answer::Ask`] leaves the request to WebView2's prompt, and the profile remembers what the person said. The other
//! two are the app's own and are not remembered: a refusal by policy is not the person's choice.
//!
//! [`reset`] is the way back from a block. Chromium stops asking once a person has chosen «Block», and also after a
//! prompt was dismissed a few times: from then on `getUserMedia` fails at once, with no prompt and no event, and an app
//! has no site settings page to undo it on.
//!
//! ```no_run
//! # #[cfg(windows)]
//! # fn on(controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller) -> windows_core::Result<()> {
//! use tauri_kit_webview::permission::{guard, Answer, Kind};
//! use tauri_kit_webview::Origin;
//!
//! let own = Origin::parse("http://tauri.localhost").expect("an origin");
//! guard(controller, move |request| {
//!     if request.kind == Kind::Camera && Origin::of(&request.address).as_ref() == Ok(&own) {
//!         Answer::Ask
//!     } else {
//!         Answer::Refuse
//!     }
//! })
//! # }
//! ```
//!
//! Windows only. On macOS the system asks the person itself, per app and not per page, and keeps the answer in its
//! Privacy settings; the framework's web view delegate decides about the page.

/// What a page asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Microphone,
    Camera,
    Geolocation,
    Notifications,
    /// Motion and light sensors.
    OtherSensors,
    ClipboardRead,
    /// Several downloads in a row without the person asking for each.
    MultipleAutomaticDownloads,
    /// Reading and writing files the person picked, again and without a picker.
    FileReadWrite,
    Autoplay,
    /// The fonts installed on the computer.
    LocalFonts,
    /// System-exclusive messages of MIDI devices.
    MidiSystemExclusiveMessages,
    /// Placing windows on the person's screens.
    WindowManagement,
    /// A kind this crate does not know — the runtime's own «unknown», or one a newer runtime added.
    Unknown,
}

impl Kind {
    /// The value WebView2 gives (`COREWEBVIEW2_PERMISSION_KIND`).
    pub fn from_raw(raw: i32) -> Self {
        match raw {
            1 => Self::Microphone,
            2 => Self::Camera,
            3 => Self::Geolocation,
            4 => Self::Notifications,
            5 => Self::OtherSensors,
            6 => Self::ClipboardRead,
            7 => Self::MultipleAutomaticDownloads,
            8 => Self::FileReadWrite,
            9 => Self::Autoplay,
            10 => Self::LocalFonts,
            11 => Self::MidiSystemExclusiveMessages,
            12 => Self::WindowManagement,
            _ => Self::Unknown,
        }
    }

    /// The value WebView2 takes (`COREWEBVIEW2_PERMISSION_KIND`); `0` for [`Kind::Unknown`].
    pub fn to_raw(self) -> i32 {
        match self {
            Self::Unknown => 0,
            Self::Microphone => 1,
            Self::Camera => 2,
            Self::Geolocation => 3,
            Self::Notifications => 4,
            Self::OtherSensors => 5,
            Self::ClipboardRead => 6,
            Self::MultipleAutomaticDownloads => 7,
            Self::FileReadWrite => 8,
            Self::Autoplay => 9,
            Self::LocalFonts => 10,
            Self::MidiSystemExclusiveMessages => 11,
            Self::WindowManagement => 12,
        }
    }
}

/// One request of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: Kind,
    /// The address that asks, as the web view gives it: of the frame the request comes from, which need not be the
    /// page the window shows.
    pub address: String,
}

/// What becomes of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The web view asks the person, and its profile remembers the answer.
    Ask,
    /// The page's call fails at once (`NotAllowedError`). The person is not asked and nothing is remembered.
    Refuse,
    /// The page gets what it asked for without the person being asked; not remembered. For a test run that stands in
    /// for the person's click — an app shipped to people has little reason to give a page this.
    Allow,
}

/// Puts `decide` in front of every permission request of the web view, for as long as the web view lives. Call once per
/// web view, on its thread; `decide` runs on that thread too, while the page waits, so it must not block. A request
/// `decide` panics on is refused.
#[cfg(windows)]
pub fn guard(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    decide: impl Fn(&Request) -> Answer + 'static,
) -> windows_core::Result<()> {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2PermissionRequestedEventArgs3, COREWEBVIEW2_PERMISSION_KIND,
        COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    use webview2_com::{take_pwstr, PermissionRequestedEventHandler};
    use windows_core::{Interface, PWSTR};

    // SAFETY: COM calls on the web view the caller holds, on its thread.
    let core = unsafe { controller.CoreWebView2()? };
    let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let request = || -> windows_core::Result<Request> {
            let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
            let mut address = PWSTR::null();
            unsafe {
                args.PermissionKind(&mut kind)?;
                args.Uri(&mut address)?;
            }
            Ok(Request {
                kind: Kind::from_raw(kind.0),
                address: take_pwstr(address),
            })
        };
        // A request that cannot be read is refused like one `decide` panics on: left alone, it would be prompted for.
        let answer = match request() {
            Ok(request) => {
                catch_unwind(AssertUnwindSafe(|| decide(&request))).unwrap_or(Answer::Refuse)
            }
            Err(_) => Answer::Refuse,
        };
        let state = match answer {
            Answer::Ask => return Ok(()),
            Answer::Refuse => COREWEBVIEW2_PERMISSION_STATE_DENY,
            Answer::Allow => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
        };
        unsafe {
            // A runtime without this interface does not keep what a handler answered.
            if let Ok(args) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                args.SetSavesInProfile(false)?;
            }
            args.SetState(state)
        }
    }));
    let mut token = 0i64;
    unsafe { core.add_PermissionRequested(&handler, &mut token) }
}

/// Makes the web view ask about `kind` for `origin` again, whether the person blocked it or dismissed the prompt too
/// often. Nothing is granted: the next request is prompted for as on the first day. `origin` is written as the web view
/// files it — scheme, host and a port that is not the scheme's own (`http://tauri.localhost`), as [`Origin`] prints one.
///
/// Two records are cleared, because neither clears the other: the decision for `origin`, and the dismissed prompts,
/// which WebView2 lets go of only with the profile's browsing history. The page's own storage, cookies and the other
/// decisions stay.
///
/// Call on the web view's thread; returns at once. `done` is called on that thread when WebView2 has finished — not
/// when this function itself returns an error, nor when the web view is closed first.
///
/// [`Origin`]: crate::Origin
#[cfg(windows)]
pub fn reset(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    kind: Kind,
    origin: &str,
    done: impl FnOnce(windows_core::Result<()>) + 'static,
) -> windows_core::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Profile2, ICoreWebView2Profile4, ICoreWebView2_13,
        COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY, COREWEBVIEW2_PERMISSION_KIND,
        COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
    };
    use webview2_com::{ClearBrowsingDataCompletedHandler, SetPermissionStateCompletedHandler};
    use windows_core::{Interface, HSTRING};

    // SAFETY: COM calls on the web view the caller holds, on its thread.
    let profile = unsafe {
        controller
            .CoreWebView2()?
            .cast::<ICoreWebView2_13>()?
            .Profile()?
    };
    let permissions = profile.cast::<ICoreWebView2Profile4>()?;
    let data = profile.cast::<ICoreWebView2Profile2>()?;

    // Whichever of the two calls ends the work tells the caller, once.
    let done = std::rc::Rc::new(std::cell::Cell::new(Some(done)));
    let finish = move |result| {
        if let Some(done) = done.take() {
            done(result);
        }
    };
    let decision_cleared = SetPermissionStateCompletedHandler::create(Box::new(move |result| {
        let after = finish.clone();
        let dismissals_cleared = ClearBrowsingDataCompletedHandler::create(Box::new(move |r| {
            after(r);
            Ok(())
        }));
        let started = result.and_then(|()| unsafe {
            data.ClearBrowsingData(
                COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY,
                &dismissals_cleared,
            )
        });
        if let Err(e) = started {
            finish(Err(e));
        }
        Ok(())
    }));
    unsafe {
        permissions.SetPermissionState(
            COREWEBVIEW2_PERMISSION_KIND(kind.to_raw()),
            &HSTRING::from(origin),
            COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
            &decision_cleared,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Kind;

    #[test]
    fn every_kind_goes_to_its_number_and_back_and_the_rest_is_unknown() {
        for raw in 1..=12 {
            let kind = Kind::from_raw(raw);
            assert_ne!(kind, Kind::Unknown, "kind {raw}");
            assert_eq!(kind.to_raw(), raw);
        }
        for raw in [0, 13, 99, -1, i32::MAX] {
            assert_eq!(Kind::from_raw(raw), Kind::Unknown, "kind {raw}");
        }
        assert_eq!(Kind::Unknown.to_raw(), 0);
    }

    /// The numbers above are the runtime's: the bindings this crate builds against say the same.
    #[cfg(windows)]
    #[test]
    fn the_raw_values_are_the_bindings_values() {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        for (raw, kind) in [
            (
                COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION,
                Kind::Unknown,
            ),
            (COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, Kind::Microphone),
            (COREWEBVIEW2_PERMISSION_KIND_CAMERA, Kind::Camera),
            (COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION, Kind::Geolocation),
            (
                COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
                Kind::Notifications,
            ),
            (
                COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
                Kind::OtherSensors,
            ),
            (
                COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
                Kind::ClipboardRead,
            ),
            (
                COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
                Kind::MultipleAutomaticDownloads,
            ),
            (
                COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE,
                Kind::FileReadWrite,
            ),
            (COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, Kind::Autoplay),
            (COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS, Kind::LocalFonts),
            (
                COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
                Kind::MidiSystemExclusiveMessages,
            ),
            (
                COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
                Kind::WindowManagement,
            ),
        ] {
            assert_eq!(Kind::from_raw(raw.0), kind);
            assert_eq!(kind.to_raw(), raw.0);
        }
    }
}
