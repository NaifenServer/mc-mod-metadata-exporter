use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

pub(crate) fn lexical_clean(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::from(".");
    }

    let mut prefix: Option<OsString> = None;
    let mut rooted = false;
    let mut stack: Vec<OsString> = Vec::new();

    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                prefix = Some(p.as_os_str().to_os_string());
            }
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = stack.last() {
                    if last.as_os_str() != OsStr::new("..") {
                        stack.pop();
                    } else if !rooted {
                        stack.push(OsString::from(".."));
                    }
                } else if !rooted {
                    stack.push(OsString::from(".."));
                }
            }
            Component::Normal(name) => stack.push(name.to_os_string()),
        }
    }

    let mut out = PathBuf::new();
    if let Some(p) = prefix {
        out.push(p);
    }
    if rooted {
        let mut os = out.into_os_string();
        os.push(std::path::MAIN_SEPARATOR_STR);
        out = PathBuf::from(os);
    }
    for name in stack {
        out.push(name);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

pub(crate) fn absolute_clean(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return lexical_clean(path);
    }
    match std::env::current_dir() {
        Ok(cwd) => lexical_clean(&cwd.join(path)),
        Err(_) => lexical_clean(path),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PathKey(PathBuf);

impl PathKey {
    pub(crate) fn new(path: &Path) -> Self {
        let abs = absolute_clean(path);
        #[cfg(windows)]
        {
            PathKey(PathBuf::from(abs.to_string_lossy().to_lowercase()))
        }
        #[cfg(not(windows))]
        {
            PathKey(abs)
        }
    }
}

pub(crate) fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_clean_unix_forms() {
        assert_eq!(lexical_clean(Path::new("")), PathBuf::from("."));
        assert_eq!(lexical_clean(Path::new(".")), PathBuf::from("."));
        assert_eq!(lexical_clean(Path::new("..")), PathBuf::from(".."));
        assert_eq!(
            lexical_clean(Path::new("a/./b/../c/")),
            PathBuf::from("a/c")
        );
        assert_eq!(lexical_clean(Path::new("a/../../b")), PathBuf::from("../b"));
        assert_eq!(lexical_clean(Path::new("/a/../b")), PathBuf::from("/b"));
        assert_eq!(lexical_clean(Path::new("../a")), PathBuf::from("../a"));
        #[cfg(not(windows))]
        {
            assert_eq!(lexical_clean(Path::new("/")), PathBuf::from("/"));
            assert_eq!(lexical_clean(Path::new("//a//b/")), PathBuf::from("/a/b"));
            assert_eq!(lexical_clean(Path::new("/../../a")), PathBuf::from("/a"));
        }
    }

    #[test]
    fn absolute_clean_relative_joins_cwd() {
        let cleaned = absolute_clean(Path::new("relative/../leaf"));
        assert!(cleaned.is_absolute());
        assert_eq!(base_name(&cleaned), "leaf");
    }

    #[cfg(not(windows))]
    #[test]
    fn base_name_unix_forms() {
        assert_eq!(base_name(Path::new("")), ".");
        assert_eq!(base_name(Path::new(".")), ".");
        assert_eq!(base_name(Path::new("..")), ".");
        assert_eq!(base_name(Path::new("/")), ".");
        assert_eq!(base_name(Path::new("///")), ".");
        assert_eq!(base_name(Path::new("/a/b/")), "b");
        assert_eq!(base_name(Path::new("/a/..")), ".");
    }

    #[cfg(unix)]
    #[test]
    fn path_key_and_clean_preserve_non_utf8() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let raw = PathBuf::from(OsString::from_vec(vec![b'/', b't', 0xff, b'x']));
        let key = PathKey::new(&raw);
        assert_eq!(key.0.as_os_str().as_bytes(), raw.as_os_str().as_bytes());
        assert_eq!(
            lexical_clean(&raw).as_os_str().as_bytes(),
            raw.as_os_str().as_bytes()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_and_unc_paths() {
        assert_eq!(
            lexical_clean(Path::new(r"C:\a\..\b\")),
            PathBuf::from(r"C:\b")
        );
        assert_eq!(
            lexical_clean(Path::new(r"\\server\share\dir\..")),
            PathBuf::from(r"\\server\share\")
        );
        assert_eq!(
            lexical_clean(Path::new(r"\\server\share")),
            PathBuf::from(r"\\server\share")
        );
        assert_eq!(lexical_clean(Path::new(r"\a\.\b")), PathBuf::from(r"\a\b"));

        assert_eq!(base_name(Path::new(r"C:\")), ".");
        assert_eq!(base_name(Path::new(r"C:\dir\file.jar")), "file.jar");
        assert_eq!(base_name(Path::new(r"\\server\share\dir")), "dir");
    }
}
