//! Which files a glTF may name. A document comes from anyone, so what it names
//! is checked before anything is opened.

use std::path::{Component, Path, PathBuf};

/// `uri` as written in a document, with its percent-encoded characters read: a
/// space or an accent in the name of a file is written so (`my%20model.bin`). A `%`
/// that starts no character is itself. Do this once, and before a path is checked.
pub fn decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let digit = |at: usize| bytes.get(at).and_then(|byte| (*byte as char).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match (byte, digit(at + 1), digit(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            _ => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `path` as a document writes it ([`decode`] reads it).
pub(crate) fn encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_graphic() && !b"%#?\"<>^`{|}".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The path in `uri` relative to the document's folder. `None` when it is
/// empty, or a place of its own: an absolute path, a drive, a network share or
/// another address.
///
/// `uri` is one that [`decode`] read. It is read the same way on every system, so `\` separates folders too, and
/// a `:` in a name is refused.
pub fn relative_path(uri: &str) -> Option<PathBuf> {
    if uri.is_empty() || uri.starts_with(['/', '\\']) || uri.contains([':', '\0']) {
        return None;
    }
    Some(uri.split(['/', '\\']).collect())
}

/// [`relative_path`], if it stays in the document's folder.
pub fn path_inside(uri: &str) -> Option<PathBuf> {
    relative_path(uri).filter(|path| steps_out(path) == 0)
}

/// How many folders above its start a relative `path` goes at most.
pub fn steps_out(path: &Path) -> usize {
    let (mut depth, mut most) = (0_usize, 0);
    for component in path.components() {
        match component {
            Component::ParentDir if depth == 0 => most += 1,
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    most
}

/// The last name in `uri`.
pub(crate) fn file_name(uri: &str) -> &str {
    uri.rsplit(['/', '\\', ':']).next().unwrap_or_default()
}
