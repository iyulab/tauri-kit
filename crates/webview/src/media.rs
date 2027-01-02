//! Files of the app's that a page plays or shows, by an id, a slice at a time.
//!
//! A page cannot open the app's files by path, and should not be able to. [`answer`] is the body of a custom URI scheme
//! that gives it some of them: the page asks for `<scheme>://localhost/<kind>/<id>`, the app says which file it has
//! registered under that, and anything else is refused. No path is ever taken from the request.
//!
//! A media element asks for a recording in ranges, and a long recording is larger than memory. So a request is answered
//! with the bytes its `Range` names — a seek and a bounded read — and never with more than `most` of them, however open
//! the range: `bytes=0-` of ten gigabytes gets the first `most`, and the element asks again from there.
//!
//! Requests and responses are the `http` crate's, as in the handlers web view libraries take. The handler decides which
//! window may ask, and runs this on a thread of its own: it reads the disk, and `find` may wait for a backend.
//!
//! ```no_run
//! use http::Request;
//! use tauri_kit_webview::media::{answer, Media, Refusal};
//!
//! let request = Request::get("media://localhost/clip/3f2504e0").header("range", "bytes=0-").body(()).unwrap();
//! let response = answer(&request, 4 << 20, |kind, id| match (kind, id) {
//!     ("clip", "3f2504e0") => Ok(Media { file: "app-data/clips/1.mp4".into(), content_type: "video/mp4".into() }),
//!     _ => Err(Refusal::NotFound),
//! });
//! assert!(response.body().len() <= 4 << 20);
//! ```

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use http::{header, HeaderValue, Method, Request, Response, StatusCode};

/// A file the app registered, and what it is. `X-Content-Type-Options: nosniff` goes with it, so the type is what the page
/// gets: an app whose files come from elsewhere names only the types it means to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// Where it is.
    pub file: PathBuf,
    /// Its media type, `video/mp4`.
    pub content_type: String,
}

/// Why the app gives no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing is registered under it (404).
    NotFound,
    /// It is registered and not for this page (403).
    Forbidden,
    /// It is not a kind of file the app shows (415).
    UnsupportedType,
    /// The app cannot tell yet, for instance while its backend starts (503).
    Unavailable,
}

/// Answers one request for `/<kind>/<id>`, with at most `most` bytes of the file `find` names.
///
/// `find` is asked only for a well-formed pair: a kind of lower-case ASCII letters and `-` (at most 32), an id of ASCII
/// letters, digits, `-` and `_` (at most 64). Anything else — another segment, a dot, an escape — is a 400, and a method
/// other than `GET` and `HEAD` a 405. A file that is gone is a 404. Without a range the file is given whole when it is no
/// longer than `most`, and is a 416 with its length otherwise.
pub fn answer<B>(
    request: &Request<B>,
    most: u64,
    find: impl FnOnce(&str, &str) -> Result<Media, Refusal>,
) -> Response<Vec<u8>> {
    let head = request.method() == Method::HEAD;
    if !head && request.method() != Method::GET {
        let mut response = refused(StatusCode::METHOD_NOT_ALLOWED);
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let Some((kind, id)) = target(request.uri().path()) else {
        return refused(StatusCode::BAD_REQUEST);
    };
    let media = match find(kind, id) {
        Ok(media) => media,
        Err(Refusal::NotFound) => return refused(StatusCode::NOT_FOUND),
        Err(Refusal::Forbidden) => return refused(StatusCode::FORBIDDEN),
        Err(Refusal::UnsupportedType) => return refused(StatusCode::UNSUPPORTED_MEDIA_TYPE),
        Err(Refusal::Unavailable) => return refused(StatusCode::SERVICE_UNAVAILABLE),
    };
    let Ok(content_type) = HeaderValue::from_str(&media.content_type) else {
        return refused(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let len = match std::fs::metadata(&media.file) {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return refused(StatusCode::NOT_FOUND),
    };
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let plan = plan_range(range, len, most);
    let (status, start, count) = match plan {
        Plan::Whole => (StatusCode::OK, 0, len),
        Plan::Part { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        Plan::Unsatisfiable => {
            let mut response = refused(StatusCode::RANGE_NOT_SATISFIABLE);
            response
                .headers_mut()
                .insert(header::CONTENT_RANGE, text(format!("bytes */{len}")));
            return response;
        }
    };
    let body = if head {
        Vec::new()
    } else {
        match read_slice(&media.file, start, count) {
            Ok(bytes) => bytes,
            Err(_) => return refused(StatusCode::INTERNAL_SERVER_ERROR),
        }
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, count.into());
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Plan::Part { start, end } = plan {
        headers.insert(
            header::CONTENT_RANGE,
            text(format!("bytes {start}-{end}/{len}")),
        );
    }
    response
}

/// An answer without a body.
fn refused(status: StatusCode) -> Response<Vec<u8>> {
    let mut response = Response::new(Vec::new());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, 0.into());
    response
}

/// Digits and ASCII words this module wrote itself.
fn text(value: String) -> HeaderValue {
    HeaderValue::try_from(value).expect("ASCII")
}

/// The kind and the id a path names, and nothing else.
fn target(path: &str) -> Option<(&str, &str)> {
    let (kind, id) = path.strip_prefix('/')?.split_once('/')?;
    let kind_ok =
        (1..=32).contains(&kind.len()) && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    let id_ok = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (kind_ok && id_ok).then_some((kind, id))
}

/// What a request asked for, as far as its `Range` header and the file's length decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// The whole file, in one 200 (only when it is no longer than the cap).
    Whole,
    /// Bytes `start..=end` of it, in a 206.
    Part { start: u64, end: u64 },
    /// Nothing the header asked for exists (or the file is too big to give whole): a 416.
    Unsatisfiable,
}

/// Reads a `Range` header against a file of `len` bytes, with no answer longer than `cap`.
///
/// - No header, or one that is not a `bytes=` range (another unit, a spec with its end before its
///   start): the header is ignored, as RFC 9110 has it — the whole file when it fits the cap,
///   otherwise [`Plan::Unsatisfiable`] (a file is never given whole past the cap).
/// - `bytes=a-b`, `bytes=a-`, `bytes=-n`: the slice, its end cut to the file, and to `cap` bytes from
///   its start. A start past the end of the file, a suffix of 0 bytes, and any range of an empty file
///   are unsatisfiable.
/// - Several ranges (`bytes=0-1,5-6`) are not served — a media element never asks — and are
///   unsatisfiable.
/// - A number too big for 64 bits is the biggest one: `bytes=0-99999999999999999999` is the whole
///   file as far as the cap allows, and a start that big is past the end.
pub fn plan_range(header: Option<&str>, len: u64, cap: u64) -> Plan {
    let whole_or_refuse = || {
        if len <= cap {
            Plan::Whole
        } else {
            Plan::Unsatisfiable
        }
    };
    let Some(header) = header else {
        return whole_or_refuse();
    };
    let header = header.trim();
    let Some((unit, specs)) = header.split_once('=') else {
        return whole_or_refuse();
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return whole_or_refuse();
    }
    let specs = specs.trim();
    if specs.contains(',') {
        return Plan::Unsatisfiable;
    }
    let Some((first, last)) = specs.split_once('-') else {
        return whole_or_refuse();
    };
    let (first, last) = (first.trim(), last.trim());
    let (start, end) = match (number(first), number(last)) {
        // bytes=a-b
        (Some(Some(a)), Some(Some(b))) => {
            if a > b {
                return whole_or_refuse();
            }
            (a, b)
        }
        // bytes=a-
        (Some(Some(a)), Some(None)) => (a, u64::MAX),
        // bytes=-n
        (Some(None), Some(Some(n))) => {
            if n == 0 || len == 0 {
                return Plan::Unsatisfiable;
            }
            (len.saturating_sub(n), len - 1)
        }
        _ => return whole_or_refuse(),
    };
    if len == 0 || start >= len {
        return Plan::Unsatisfiable;
    }
    let end = end
        .min(len - 1)
        .min(start.saturating_add(cap.saturating_sub(1)));
    Plan::Part { start, end }
}

/// A run of digits as a number, saturating at `u64::MAX`; `Some(None)` is no digits at all and `None`
/// is something that is not digits.
fn number(text: &str) -> Option<Option<u64>> {
    if text.is_empty() {
        return Some(None);
    }
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Some(text.parse::<u64>().unwrap_or(u64::MAX)))
}

/// `len` bytes of the file from `start`: a seek and a bounded read, never the file.
fn read_slice(path: &Path, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    let read = file.take(len).read_to_end(&mut bytes)?;
    if read as u64 != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the file is shorter than it was",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAP: u64 = 100;

    fn plan(header: &str, len: u64) -> Plan {
        plan_range(Some(header), len, CAP)
    }

    #[test]
    fn a_closed_range_is_that_slice() {
        assert_eq!(plan("bytes=0-9", 1000), Plan::Part { start: 0, end: 9 });
        assert_eq!(plan("bytes=10-10", 1000), Plan::Part { start: 10, end: 10 });
        assert_eq!(plan("Bytes = 5-6", 1000), Plan::Part { start: 5, end: 6 });
    }

    #[test]
    fn an_open_range_runs_to_the_cap_not_to_the_end() {
        assert_eq!(plan("bytes=0-", 1000), Plan::Part { start: 0, end: 99 });
        assert_eq!(
            plan("bytes=500-", 1000),
            Plan::Part {
                start: 500,
                end: 599
            }
        );
        assert_eq!(
            plan("bytes=950-", 1000),
            Plan::Part {
                start: 950,
                end: 999
            }
        );
    }

    #[test]
    fn a_range_past_the_cap_or_the_end_is_cut() {
        assert_eq!(plan("bytes=0-999", 1000), Plan::Part { start: 0, end: 99 });
        assert_eq!(
            plan("bytes=990-5000", 1000),
            Plan::Part {
                start: 990,
                end: 999
            }
        );
    }

    #[test]
    fn a_suffix_range_is_the_end_of_the_file_cut_to_the_cap() {
        assert_eq!(
            plan("bytes=-10", 1000),
            Plan::Part {
                start: 990,
                end: 999
            }
        );
        assert_eq!(
            plan("bytes=-500", 1000),
            Plan::Part {
                start: 500,
                end: 599
            }
        );
        assert_eq!(plan("bytes=-5000", 50), Plan::Part { start: 0, end: 49 });
        assert_eq!(plan("bytes=-0", 1000), Plan::Unsatisfiable);
    }

    #[test]
    fn a_start_past_the_end_is_unsatisfiable() {
        assert_eq!(plan("bytes=1000-", 1000), Plan::Unsatisfiable);
        assert_eq!(plan("bytes=1000-1005", 1000), Plan::Unsatisfiable);
        assert_eq!(
            plan("bytes=99999999999999999999-", 1000),
            Plan::Unsatisfiable
        );
    }

    #[test]
    fn a_number_too_big_for_64_bits_is_the_biggest_one() {
        assert_eq!(
            plan("bytes=0-99999999999999999999", 1000),
            Plan::Part { start: 0, end: 99 }
        );
        assert_eq!(
            plan("bytes=-99999999999999999999", 50),
            Plan::Part { start: 0, end: 49 }
        );
        // the end of a range that starts at the last bytes must not overflow when the cap is added
        assert_eq!(
            plan_range(Some("bytes=18446744073709551000-"), u64::MAX, u64::MAX),
            Plan::Part {
                start: 18446744073709551000,
                end: u64::MAX - 1
            }
        );
    }

    #[test]
    fn an_empty_file_has_no_range_but_is_the_whole() {
        assert_eq!(plan("bytes=0-", 0), Plan::Unsatisfiable);
        assert_eq!(plan("bytes=-5", 0), Plan::Unsatisfiable);
        assert_eq!(plan_range(None, 0, CAP), Plan::Whole);
    }

    #[test]
    fn several_ranges_are_not_served() {
        assert_eq!(plan("bytes=0-1,5-6", 1000), Plan::Unsatisfiable);
        assert_eq!(plan("bytes=0-1, 5-", 1000), Plan::Unsatisfiable);
    }

    #[test]
    fn no_header_is_the_whole_file_only_under_the_cap() {
        assert_eq!(plan_range(None, 100, CAP), Plan::Whole);
        assert_eq!(plan_range(None, 101, CAP), Plan::Unsatisfiable);
    }

    #[test]
    fn a_header_that_is_not_a_byte_range_is_ignored() {
        assert_eq!(plan("items=0-9", 50), Plan::Whole);
        assert_eq!(plan("bytes", 50), Plan::Whole);
        assert_eq!(plan("bytes=abc", 50), Plan::Whole);
        assert_eq!(
            plan("bytes=5-3", 50),
            Plan::Whole,
            "a start after its end is not a range"
        );
        assert_eq!(plan("bytes=a-3", 50), Plan::Whole);
        assert_eq!(plan("bytes=-", 50), Plan::Whole);
        assert_eq!(
            plan("bytes=5-3", 5000),
            Plan::Unsatisfiable,
            "ignored, and too big to give whole"
        );
    }

    #[test]
    fn a_path_names_a_kind_and_an_id_and_nothing_else() {
        assert_eq!(
            target("/clip/3f2a9b1c-0000-4000-8000-000000000001"),
            Some(("clip", "3f2a9b1c-0000-4000-8000-000000000001"))
        );
        assert_eq!(
            target("/small-picture/abc_DEF-1"),
            Some(("small-picture", "abc_DEF-1"))
        );
        for bad in [
            "/",
            "/clip",
            "/clip/",
            "//x",
            "/clip/../x",
            "/clip/a/b",
            "/clip/a.mp4",
            "/Clip/a",
            "/clip/a b",
            "/clip/%2e%2e",
            "/clip/C:\\x",
            "clip/a",
            "/cl1p/a",
        ] {
            assert_eq!(target(bad), None, "{bad}");
        }
        assert_eq!(target(&format!("/clip/{}", "a".repeat(65))), None);
    }

    fn file(bytes: &[u8]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        file
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// Asks an app that knows `/clip/abc`.
    fn ask(method: Method, path: &str, range: Option<&str>, known: &Path) -> Response<Vec<u8>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("media://localhost{path}"));
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        answer(&request.body(()).unwrap(), CAP, |kind, id| {
            match (kind, id) {
                ("clip", "abc") => Ok(Media {
                    file: known.to_owned(),
                    content_type: "video/mp4".into(),
                }),
                (_, "forbidden") => Err(Refusal::Forbidden),
                (_, "program") => Err(Refusal::UnsupportedType),
                (_, "starting") => Err(Refusal::Unavailable),
                _ => Err(Refusal::NotFound),
            }
        })
    }

    #[test]
    fn a_range_is_answered_with_that_slice_and_what_it_is_of() {
        let bytes = sample(1000);
        let file = file(&bytes);
        let response = ask(Method::GET, "/clip/abc", Some("bytes=300-"), file.path());
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        for (name, value) in [
            (header::CONTENT_RANGE, "bytes 300-399/1000"),
            (header::CONTENT_LENGTH, "100"),
            (header::ACCEPT_RANGES, "bytes"),
            (header::CONTENT_TYPE, "video/mp4"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ] {
            assert_eq!(response.headers()[&name], value, "{name}");
        }
        assert_eq!(response.body(), &bytes[300..400]);
    }

    #[test]
    fn a_file_is_given_whole_only_within_the_limit() {
        let small = file(&sample(80));
        let response = ask(Method::GET, "/clip/abc", None, small.path());
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_RANGE));
        assert_eq!(response.body(), &sample(80));

        let big = file(&sample(1000));
        for range in [None, Some("bytes=5000-")] {
            let response = ask(Method::GET, "/clip/abc", range, big.path());
            assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */1000");
            assert!(response.body().is_empty());
        }
    }

    #[test]
    fn what_the_app_does_not_give_has_a_status_of_its_own_and_no_body() {
        let file = file(&sample(10));
        for (path, status) in [
            ("/clip/unknown", 404),
            ("/other/abc", 404),
            ("/clip/forbidden", 403),
            ("/clip/program", 415),
            ("/clip/starting", 503),
            ("/", 400),
        ] {
            let response = ask(Method::GET, path, Some("bytes=0-"), file.path());
            assert_eq!(response.status().as_u16(), status, "{path}");
            assert!(response.body().is_empty(), "{path}");
        }
    }

    #[test]
    fn the_app_is_never_asked_about_a_path() {
        for path in [
            "/clip/C:/x.ini",
            "/clip/..%5C..%5Cx",
            "/clip/%2e%2e/%2e%2e/x",
            "/clip/a.b",
        ] {
            let request = Request::get(format!("media://localhost{path}"))
                .body(())
                .unwrap();
            let response = answer(&request, CAP, |kind, id| panic!("asked for {kind} {id}"));
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }

    #[test]
    fn a_registered_file_that_is_gone_or_a_folder_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        for path in [dir.path().join("gone.mp4"), dir.path().to_owned()] {
            assert_eq!(
                ask(Method::GET, "/clip/abc", Some("bytes=0-"), &path).status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[test]
    fn only_get_and_head_are_answered_and_head_has_no_body() {
        let file = file(&sample(500));
        let post = ask(Method::POST, "/clip/abc", None, file.path());
        assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(post.headers()[header::ALLOW], "GET, HEAD");
        let head = ask(Method::HEAD, "/clip/abc", Some("bytes=0-"), file.path());
        assert_eq!(head.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(head.headers()[header::CONTENT_LENGTH], "100");
        assert!(head.body().is_empty());
    }

    #[test]
    fn a_file_that_shrank_since_it_was_measured_is_an_error_not_a_short_body() {
        let file = file(&sample(10));
        assert!(read_slice(file.path(), 0, 20).is_err());
        assert_eq!(read_slice(file.path(), 4, 3).unwrap(), vec![4, 5, 6]);
    }
}
