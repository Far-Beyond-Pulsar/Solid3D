//! Which files a glTF may name. A document comes from anyone, so what it names
//! is checked before anything is opened.

use std::path::{Component, Path, PathBuf};

/// The path in `uri` relative to the document's folder. `None` when it is
/// empty, or a place of its own: an absolute path, a drive, a network share or
/// another address.
///
/// It is read the same way on every system, so `\` separates folders too, and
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
