//! Files that arrive in pieces and live only as long as something works on them.
//!
//! A page that records or receives something holds bytes; the code that works on them often wants a file. One request
//! body cannot carry tens of megabytes into every web view, so the page cuts them up, and the app has to put them
//! together without trusting what the page says: not the name, not the order, not that the last piece ever comes.
//! [`Pieces`] does that part. How a piece reaches the app — a command, a request, which headers — stays the app's.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Begins the name of every folder [`Pieces`] makes; the sweep of what an earlier process left touches nothing else.
const FOLDER_PREFIX: &str = ".tauri-kit-pieces-";

/// The longest id and the longest name (without its extension) that is kept.
const LONGEST: usize = 64;

/// What [`Pieces`] takes at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PieceLimits {
    /// Bytes of one whole file, counted as the pieces arrive.
    pub file_bytes: u64,
    /// Bytes of one piece.
    pub piece_bytes: usize,
    /// Files being received at once, so that a page which begins many and finishes none is stopped.
    pub files: usize,
}

/// Why a piece, or a file, was not taken. What had arrived of that file is removed by then.
#[derive(Debug)]
#[non_exhaustive]
pub enum PieceError {
    /// The id is empty, longer than 64 characters or holds something other than ASCII letters, digits, `-` and `_`.
    NotAnId,
    /// Nothing was begun under this id, or it was refused, finished or given up.
    NotBegun,
    /// A file was already being received under this id.
    AlreadyBegun,
    /// As many files as [`PieceLimits::files`] are being received.
    TooManyFiles,
    /// The name does not end in an extension the app takes. Holds the one it has, in lower case, without the dot.
    Extension(String),
    /// A piece is longer than [`PieceLimits::piece_bytes`].
    PieceTooLarge {
        /// Its length.
        bytes: usize,
    },
    /// A piece came before or after its turn.
    OutOfOrder {
        /// The number it came with.
        came: u32,
        /// The number whose turn it was.
        next: u32,
    },
    /// With this piece the file would be longer than [`PieceLimits::file_bytes`].
    FileTooLarge,
    /// The file ended without a byte.
    Empty,
    /// The disk refused.
    Io(io::Error),
}

impl fmt::Display for PieceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PieceError::NotAnId => f.write_str("not an id a file can arrive under"),
            PieceError::NotBegun => f.write_str("no file is being received under this id"),
            PieceError::AlreadyBegun => {
                f.write_str("a file is already being received under this id")
            }
            PieceError::TooManyFiles => f.write_str("too many files are being received"),
            PieceError::Extension(extension) => {
                write!(f, "a file ending in .{extension} is not taken")
            }
            PieceError::PieceTooLarge { bytes } => {
                write!(f, "a piece of {bytes} bytes is too long")
            }
            PieceError::OutOfOrder { came, next } => {
                write!(f, "piece {came} came when it was the turn of {next}")
            }
            PieceError::FileTooLarge => f.write_str("the file is longer than is taken"),
            PieceError::Empty => f.write_str("the file has no bytes"),
            PieceError::Io(e) => write!(f, "the piece could not be written: {e}"),
        }
    }
}

impl std::error::Error for PieceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PieceError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for PieceError {
    fn from(e: io::Error) -> Self {
        PieceError::Io(e)
    }
}

/// Puts files together from pieces, each in a folder of its own inside one folder of the app's.
///
/// [`begin`](Pieces::begin) a file, [`append`](Pieces::append) its pieces in order from 0, and [`finish`](Pieces::finish)
/// it: the answer is a [`Received`], whose file is there until it is dropped. Any refusal removes what had arrived. The
/// first file a `Pieces` begins also removes what an earlier process left half-received in the folder — so make one
/// `Pieces` for a folder, and give two running copies of an app two folders.
///
/// ```no_run
/// # fn main() -> Result<(), tauri_kit_fs::PieceError> {
/// use tauri_kit_fs::{PieceLimits, Pieces};
/// let limits = PieceLimits { file_bytes: 256 << 20, piece_bytes: 8 << 20, files: 8 };
/// let pieces = Pieces::new("app-data/incoming", limits);
/// pieces.begin("3f2504e0", "Voice memo.wav", &["wav"])?;
/// pieces.append("3f2504e0", 0, b"RIFF")?;
/// pieces.append("3f2504e0", 1, b"....")?;
/// let memo = pieces.finish("3f2504e0")?;
/// println!("{}", memo.path().display()); // …/Voice_memo.wav, gone once `memo` is dropped
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Pieces {
    folder: PathBuf,
    limits: PieceLimits,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    swept: bool,
    arriving: HashMap<String, Arriving>,
}

/// A file on its way in. Dropped without being finished, it takes what had arrived with it.
#[derive(Debug)]
struct Arriving {
    received: Received,
    next: u32,
    bytes: u64,
}

/// A file that has come whole. It is removed, with the folder made for it, when this is dropped: keep it for as long as
/// something reads the file.
#[derive(Debug)]
pub struct Received {
    file: PathBuf,
}

impl Received {
    /// Where the file is. It is alone in its folder, so a program that writes beside what it reads has room to.
    pub fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        if let Some(folder) = self.file.parent() {
            // What cannot be removed now is removed by the next process's sweep.
            let _ = crate::patiently(|| fs::remove_dir_all(folder));
        }
    }
}

impl Pieces {
    /// Receives files in `folder`, which is made when the first one begins.
    pub fn new(folder: impl Into<PathBuf>, limits: PieceLimits) -> Self {
        Pieces {
            folder: folder.into(),
            limits,
            state: Mutex::default(),
        }
    }

    /// Begins a file under `id`, which the sender chose: ASCII letters, digits, `-` and `_`, at most 64.
    ///
    /// `suggested_name` is taken as [`received_name`] says; `extensions` are the ones the app takes, in lower case without
    /// the dot.
    pub fn begin(
        &self,
        id: &str,
        suggested_name: &str,
        extensions: &[&str],
    ) -> Result<(), PieceError> {
        let mut state = self.state();
        if !is_id(id) {
            return Err(PieceError::NotAnId);
        }
        if state.arriving.remove(id).is_some() {
            return Err(PieceError::AlreadyBegun);
        }
        if state.arriving.len() >= self.limits.files {
            return Err(PieceError::TooManyFiles);
        }
        let name = received_name(suggested_name, extensions).map_err(PieceError::Extension)?;
        if !state.swept {
            sweep(&self.folder);
            state.swept = true;
        }
        fs::create_dir_all(&self.folder)?;
        let own = self.folder.join(folder_name());
        fs::create_dir(&own)?;
        let received = Received {
            file: own.join(name),
        };
        fs::File::create_new(received.path())?;
        state.arriving.insert(
            id.to_owned(),
            Arriving {
                received,
                next: 0,
                bytes: 0,
            },
        );
        Ok(())
    }

    /// Adds piece `number`, counted from 0, to the file begun under `id`.
    pub fn append(&self, id: &str, number: u32, bytes: &[u8]) -> Result<(), PieceError> {
        let mut state = self.state();
        // Taken out, and put back only when the piece is in: a refusal drops it.
        let mut arriving = state.arriving.remove(id).ok_or(PieceError::NotBegun)?;
        if bytes.len() > self.limits.piece_bytes {
            return Err(PieceError::PieceTooLarge { bytes: bytes.len() });
        }
        if number != arriving.next {
            return Err(PieceError::OutOfOrder {
                came: number,
                next: arriving.next,
            });
        }
        let total = arriving.bytes.saturating_add(bytes.len() as u64);
        if total > self.limits.file_bytes {
            return Err(PieceError::FileTooLarge);
        }
        crate::patiently(|| {
            fs::OpenOptions::new()
                .append(true)
                .open(arriving.received.path())
        })?
        .write_all(bytes)?;
        arriving.bytes = total;
        arriving.next += 1;
        state.arriving.insert(id.to_owned(), arriving);
        Ok(())
    }

    /// Ends the file begun under `id` and hands it over. One without a byte is refused.
    pub fn finish(&self, id: &str) -> Result<Received, PieceError> {
        let arriving = self
            .state()
            .arriving
            .remove(id)
            .ok_or(PieceError::NotBegun)?;
        if arriving.bytes == 0 {
            return Err(PieceError::Empty);
        }
        Ok(arriving.received)
    }

    /// Gives up the file begun under `id` and removes what had arrived; nothing happens if there is none.
    pub fn abandon(&self, id: &str) {
        self.state().arriving.remove(id);
    }

    /// A panic while the lock was held leaves nothing half-done here that the next call could trip over.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The name a received file gets from the one its sender suggests: the last part of it (after any `/` or `\`), its stem cut
/// to 64 characters with everything but ASCII letters, digits, `.`, `-` and `_` turned into `_`, and its extension in lower
/// case. `file` stands in for a stem that leaves nothing, and a name Windows keeps for a device (`con.wav`) gets a `_` in
/// front. Refused, with the extension it has, unless that is one of `extensions`.
pub fn received_name(suggested: &str, extensions: &[&str]) -> Result<String, String> {
    let last = suggested.rsplit(['/', '\\']).next().unwrap_or_default();
    let (stem, extension) = last.rsplit_once('.').unwrap_or((last, ""));
    let extension = extension.to_ascii_lowercase();
    if extension.is_empty() || !extensions.contains(&extension.as_str()) {
        return Err(extension);
    }
    let safe: String = stem
        .chars()
        .take(LONGEST)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = match safe.trim_matches('.') {
        "" => "file".to_owned(),
        stem if is_device(stem) => format!("_{stem}"),
        stem => stem.to_owned(),
    };
    Ok(format!("{stem}.{extension}"))
}

/// Whether Windows takes a file of this name for a device, whatever follows its first dot.
fn is_device(stem: &str) -> bool {
    let first = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(first.as_str(), "con" | "prn" | "aux" | "nul")
        || (first.len() == 4
            && (first.starts_with("com") || first.starts_with("lpt"))
            && first.ends_with(|c: char| c.is_ascii_digit()))
}

fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= LONGEST
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn folder_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{FOLDER_PREFIX}{now:x}-{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Removes what earlier processes left in `folder`. Only leftovers: one that cannot be removed stays for the next time.
fn sweep(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(FOLDER_PREFIX)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAV: &[&str] = &["wav"];
    const LIMITS: PieceLimits = PieceLimits {
        file_bytes: 10,
        piece_bytes: 4,
        files: 2,
    };

    fn pieces() -> (tempfile::TempDir, Pieces) {
        let dir = tempfile::tempdir().unwrap();
        let pieces = Pieces::new(dir.path().join("incoming"), LIMITS);
        (dir, pieces)
    }

    fn left(pieces: &Pieces) -> usize {
        fs::read_dir(&pieces.folder).map_or(0, Iterator::count)
    }

    #[test]
    fn pieces_in_order_become_one_file_that_lives_as_long_as_it_is_held() {
        let (_dir, pieces) = pieces();
        pieces.begin("a", "Voice memo.WAV", WAV).unwrap();
        pieces.append("a", 0, b"abcd").unwrap();
        pieces.append("a", 1, b"").unwrap();
        pieces.append("a", 2, b"ef").unwrap();
        let received = pieces.finish("a").unwrap();
        assert_eq!(fs::read(received.path()).unwrap(), b"abcdef");
        assert_eq!(received.path().file_name().unwrap(), "Voice_memo.wav");
        assert_eq!(
            received.path().parent().unwrap().parent().unwrap(),
            pieces.folder
        );
        assert!(
            matches!(pieces.finish("a"), Err(PieceError::NotBegun)),
            "handed over once"
        );
        drop(received);
        assert_eq!(left(&pieces), 0);
    }

    #[test]
    fn two_files_of_one_name_do_not_meet() {
        let (_dir, pieces) = pieces();
        for (id, bytes) in [("a", b"1"), ("b", b"2")] {
            pieces.begin(id, "x.wav", WAV).unwrap();
            pieces.append(id, 0, bytes).unwrap();
        }
        let (a, b) = (pieces.finish("a").unwrap(), pieces.finish("b").unwrap());
        drop(a);
        assert_eq!(fs::read(b.path()).unwrap(), b"2");
    }

    #[test]
    fn a_refused_piece_takes_the_file_with_it_and_frees_its_id() {
        let (_dir, pieces) = pieces();
        let begin = || {
            pieces.begin("a", "x.wav", WAV).unwrap();
            pieces.append("a", 0, b"abcd").unwrap();
            assert_eq!(left(&pieces), 1);
        };
        begin();
        assert!(matches!(
            pieces.append("a", 2, b"x"),
            Err(PieceError::OutOfOrder { came: 2, next: 1 })
        ));
        assert_eq!(left(&pieces), 0);
        begin();
        assert!(
            matches!(
                pieces.append("a", 0, b"x"),
                Err(PieceError::OutOfOrder { came: 0, next: 1 })
            ),
            "sent twice"
        );
        assert_eq!(left(&pieces), 0);
        begin();
        assert!(matches!(
            pieces.append("a", 1, b"12345"),
            Err(PieceError::PieceTooLarge { bytes: 5 })
        ));
        assert_eq!(left(&pieces), 0);
        begin();
        assert!(matches!(
            pieces.begin("a", "x.wav", WAV),
            Err(PieceError::AlreadyBegun)
        ));
        assert_eq!(left(&pieces), 0);
        assert!(matches!(
            pieces.append("a", 1, b"x"),
            Err(PieceError::NotBegun)
        ));
    }

    #[test]
    fn a_file_may_be_exactly_as_long_as_the_limit_and_no_longer() {
        let (_dir, pieces) = pieces();
        pieces.begin("a", "x.wav", WAV).unwrap();
        pieces.append("a", 0, b"abcd").unwrap();
        pieces.append("a", 1, b"abcd").unwrap();
        pieces.append("a", 2, b"ab").unwrap();
        assert!(matches!(
            pieces.append("a", 3, b"x"),
            Err(PieceError::FileTooLarge)
        ));
        assert_eq!(left(&pieces), 0);
    }

    #[test]
    fn a_file_without_a_byte_is_refused() {
        let (_dir, pieces) = pieces();
        pieces.begin("a", "x.wav", WAV).unwrap();
        pieces.append("a", 0, b"").unwrap();
        assert!(matches!(pieces.finish("a"), Err(PieceError::Empty)));
        assert_eq!(left(&pieces), 0);
    }

    #[test]
    fn only_so_many_files_arrive_at_once() {
        let (_dir, pieces) = pieces();
        pieces.begin("a", "x.wav", WAV).unwrap();
        pieces.begin("b", "x.wav", WAV).unwrap();
        assert!(matches!(
            pieces.begin("c", "x.wav", WAV),
            Err(PieceError::TooManyFiles)
        ));
        pieces.abandon("a");
        pieces.abandon("never");
        pieces.begin("c", "x.wav", WAV).unwrap();
        assert_eq!(left(&pieces), 2);
    }

    #[test]
    fn the_first_file_sweeps_what_an_earlier_process_left_and_nothing_else() {
        let (dir, _) = pieces();
        let folder = dir.path().join("incoming");
        let old = folder.join(folder_name());
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("x.wav"), b"half").unwrap();
        fs::create_dir(folder.join("not ours")).unwrap();

        let pieces = Pieces::new(&folder, LIMITS);
        pieces.begin("a", "x.wav", WAV).unwrap();
        assert!(!old.exists());
        assert!(folder.join("not ours").exists());
        pieces.begin("b", "x.wav", WAV).unwrap();
        pieces.append("a", 0, b"still here").unwrap_err();
        pieces.append("b", 0, b"ok").unwrap();
    }

    #[test]
    fn an_id_cannot_be_a_path() {
        let (_dir, pieces) = pieces();
        for id in ["", "..", "a/b", "a\\b", "a b", "%2e", "é", &"a".repeat(65)] {
            assert!(
                matches!(pieces.begin(id, "x.wav", WAV), Err(PieceError::NotAnId)),
                "{id:?}"
            );
        }
        pieces.begin(&"a".repeat(64), "x.wav", WAV).unwrap();
    }

    #[test]
    fn a_suggested_name_keeps_only_what_is_safe() {
        for (suggested, name) in [
            ("clip.webm", "clip.webm"),
            ("..\\..\\Evil Name!.wav", "Evil_Name_.wav"),
            ("C:/Windows/System32/x.WAV", "x.wav"),
            ("음성.wav", "__.wav"),
            ("a.b.wav", "a.b.wav"),
            (".wav", "file.wav"),
            ("....wav", "file.wav"),
            ("con.wav", "_con.wav"),
            ("LPT1.old.wav", "_LPT1.old.wav"),
            ("console.wav", "console.wav"),
        ] {
            assert_eq!(
                received_name(suggested, &["wav", "webm"]).as_deref(),
                Ok(name),
                "{suggested}"
            );
        }
        let long = received_name(&format!("{}.wav", "a".repeat(200)), WAV).unwrap();
        assert_eq!(long.len(), 64 + ".wav".len());
    }

    #[test]
    fn a_name_with_another_extension_or_none_is_refused_with_the_one_it_has() {
        assert_eq!(received_name("a.wav.EXE", WAV), Err("exe".to_owned()));
        assert_eq!(received_name("a", WAV), Err(String::new()));
        assert_eq!(received_name("a.", &[""]), Err(String::new()));
        let (_dir, pieces) = pieces();
        assert!(
            matches!(pieces.begin("a", "a.exe", WAV), Err(PieceError::Extension(e)) if e == "exe")
        );
        assert_eq!(left(&pieces), 0);
    }
}
