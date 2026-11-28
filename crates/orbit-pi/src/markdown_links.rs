//! Classification and resolution for Markdown text links. Resolve only on a worker.

use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileLinkAction {
    Open,
    Reveal,
    CopyPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileLocation {
    pub line: u32,
    pub column: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MarkdownLink<'a> {
    External(&'a str),
    File(&'a str),
    Inert,
}

pub(crate) fn classify(target: &str) -> MarkdownLink<'_> {
    let target = target.trim();
    let target = target
        .strip_prefix('<')
        .and_then(|path| path.strip_suffix('>'))
        .unwrap_or(target);
    if target.is_empty() || target.starts_with('#') {
        return MarkdownLink::Inert;
    }
    if is_file_url(target) || is_drive_path(target) {
        return MarkdownLink::File(target);
    }
    let (scheme, rest) = target.split_once(':').unwrap_or_default();
    if target.starts_with("//")
        || ["http", "https", "mailto", "ftp"].iter().any(|known| scheme.eq_ignore_ascii_case(known))
    {
        MarkdownLink::External(target)
    } else if !scheme.is_empty() && rest.starts_with("//") {
        MarkdownLink::Inert
    } else {
        MarkdownLink::File(target)
    }
}

fn is_file_url(target: &str) -> bool {
    target.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
}

fn is_drive_path(target: &str) -> bool {
    matches!(target.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn line_number(value: &str) -> Option<u32> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|&number| number > 0)
}

fn location_suffix(target: &str) -> Option<(&str, FileLocation)> {
    if let Some((path, line)) = target.rsplit_once("#L") {
        if let Some(line) = line_number(line) {
            return Some((path, FileLocation { line, column: None }));
        }
    }
    let (path, last) = target.rsplit_once(':')?;
    let last = line_number(last)?;
    if let Some((path, line)) = path.rsplit_once(':') {
        if let Some(line) = line_number(line) {
            return Some((path, FileLocation { line, column: Some(last) }));
        }
    }
    Some((path, FileLocation { line: last, column: None }))
}

#[derive(Debug)]
pub(crate) struct ResolvedFileLink {
    pub path: PathBuf,
    pub directory: bool,
    pub location: Option<FileLocation>,
}

#[derive(Debug)]
pub(crate) enum ResolveError {
    Invalid,
    Io { path: PathBuf, error: io::Error },
}

/// Raw paths keep their spelling, including literal `%`, `#` and `:`.
/// If an exact path is absent, try its editor-style location suffix. A file
/// URL already distinguishes a literal `#` (%23) from a location fragment.
pub(crate) fn resolve(
    target: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> Result<ResolvedFileLink, ResolveError> {
    let (exact, suffix) = if is_file_url(target) {
        let url = url::Url::parse(target).map_err(|_| ResolveError::Invalid)?;
        if !target.get(5..).is_some_and(|path| path.starts_with("//"))
            || url.host_str().is_some_and(|host| !host.eq_ignore_ascii_case("localhost"))
            || url.query().is_some()
        {
            return Err(ResolveError::Invalid);
        }
        let exact = url.to_file_path().ok();
        if let Some(fragment) = url.fragment() {
            let line = fragment.strip_prefix('L').and_then(line_number).ok_or(ResolveError::Invalid)?;
            return inspect(exact.ok_or(ResolveError::Invalid)?, Some(FileLocation { line, column: None }));
        }
        let suffix = location_suffix(url.path()).and_then(|(path, location)| {
            // Strip the suffix from the original URL before decoding, so a
            // percent-encoded colon stays part of the actual filename.
            let suffix_len = url.path().len() - path.len();
            let base = url.as_str().get(..url.as_str().len() - suffix_len)?;
            let path = url::Url::parse(base).ok()?.to_file_path().ok()?;
            Some((path, location))
        });
        (exact, suffix)
    } else {
        let exact = absolute_path(target, cwd, home).ok();
        let suffix = location_suffix(target)
            .and_then(|(path, location)| Some((absolute_path(path, cwd, home).ok()?, location)));
        (exact, suffix)
    };
    let exact = exact.filter(|path| {
        // On Windows a colon after the drive can denote an alternate data
        // stream. A line suffix must never be passed through as one.
        !cfg!(windows) || !path.iter().skip(1).any(|part| part.to_string_lossy().contains(':'))
    });
    let result = match exact {
        Some(path) => inspect(path, None),
        None => Err(ResolveError::Invalid),
    };
    match (result, suffix) {
        (Err(ResolveError::Invalid), Some((path, location))) => inspect(path, Some(location)),
        (Err(ResolveError::Io { error, .. }), Some((path, location)))
            if error.kind() == io::ErrorKind::NotFound => inspect(path, Some(location)),
        (result, _) => result,
    }
}

fn absolute_path(target: &str, cwd: Option<&Path>, home: Option<&Path>) -> Result<PathBuf, ResolveError> {
    if target.is_empty() || target.contains('\0') || target.starts_with("//") || target.starts_with(r"\\") {
        return Err(ResolveError::Invalid);
    }
    let path = Path::new(target);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if is_drive_path(target) || path.has_root() || matches!(path.components().next(), Some(std::path::Component::Prefix(_))) {
        return Err(ResolveError::Invalid);
    }
    let home_child = target.strip_prefix("~/").or_else(|| if cfg!(windows) { target.strip_prefix("~\\") } else { None });
    let path = if target == "~" || home_child.is_some() {
        home.ok_or(ResolveError::Invalid)?.join(home_child.unwrap_or_default())
    } else {
        cwd.ok_or(ResolveError::Invalid)?.join(path)
    };
    path.is_absolute().then_some(path).ok_or(ResolveError::Invalid)
}

fn inspect(path: PathBuf, location: Option<FileLocation>) -> Result<ResolvedFileLink, ResolveError> {
    if path.as_os_str().as_encoded_bytes().contains(&0)
        || (cfg!(windows) && path.iter().skip(1).any(|part| part.to_string_lossy().contains(':')))
    {
        return Err(ResolveError::Invalid);
    }
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_dir() || metadata.is_file() => Ok(ResolvedFileLink {
            path,
            directory: metadata.is_dir(),
            location,
        }),
        Ok(_) => Err(ResolveError::Invalid),
        Err(error) => Err(ResolveError::Io { path, error }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_links_classify_web_relative_and_local_urls() {
        assert_eq!(classify("https://example.test/x:2#L8"), MarkdownLink::External("https://example.test/x:2#L8"));
        assert_eq!(classify("mailto:editor@example.test"), MarkdownLink::External("mailto:editor@example.test"));
        assert_eq!(classify("<FILE:///tmp/a%20b#L2>"), MarkdownLink::File("FILE:///tmp/a%20b#L2"));
        assert_eq!(classify("README.md:12:3"), MarkdownLink::File("README.md:12:3"));
        assert_eq!(classify("../a #1.md"), MarkdownLink::File("../a #1.md"));
        assert_eq!(classify(r"C:\repo\a.md:12"), MarkdownLink::File(r"C:\repo\a.md:12"));
        assert_eq!(classify("javascript:alert(1)"), MarkdownLink::File("javascript:alert(1)"));
        assert_eq!(classify("#L3"), MarkdownLink::Inert);
    }

    #[test]
    fn file_links_resolve_from_worktree_home_and_encoded_url() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        let worktree = root.path().join("worktree");
        let name = "文档 (draft) 100% #1.md";
        std::fs::create_dir(&checkout).unwrap();
        std::fs::create_dir(&worktree).unwrap();
        std::fs::write(checkout.join(name), "main").unwrap();
        let file = worktree.join(name);
        std::fs::write(&file, "worktree").unwrap();
        let encoded = url::Url::from_file_path(&file).unwrap();
        for (target, line, column) in [
            (format!("{name}:12:3"), 12, Some(3)),
            (format!("~/worktree/{name}#L4"), 4, None),
            (format!("{}:8", file.display()), 8, None),
            (format!("{encoded}#L7"), 7, None),
            (format!("{encoded}:9:2"), 9, Some(2)),
        ] {
            let resolved = resolve(&target, Some(&worktree), Some(root.path())).unwrap();
            assert_eq!(resolved.path, file);
            assert_eq!(resolved.location, Some(FileLocation { line, column }));
        }
        assert!(resolve(".", Some(&worktree), None).unwrap().directory);
        assert!(matches!(resolve("absent.md:4", Some(&worktree), None), Err(ResolveError::Io { path, error }) if path == worktree.join("absent.md") && error.kind() == io::ErrorKind::NotFound));
        assert!(matches!(resolve("file://remote.example/tmp/a", Some(&worktree), None), Err(ResolveError::Invalid)));
        assert!(matches!(resolve(name, None, None), Err(ResolveError::Invalid)));
    }

    #[cfg(unix)]
    #[test]
    fn file_links_prefer_literal_names_to_location_suffixes() {
        let root = tempfile::tempdir().unwrap();
        for name in ["README.md", "README.md:8:2", "README.md#L4"] {
            std::fs::write(root.path().join(name), "contents").unwrap();
        }
        for name in ["README.md:8:2", "README.md#L4"] {
            let resolved = resolve(name, Some(root.path()), None).unwrap();
            assert_eq!(resolved.path, root.path().join(name));
            assert_eq!(resolved.location, None);
        }
    }
}
