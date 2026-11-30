//! What the dynamic loader says when it cannot start a program for lack of a
//! system library, as `devlanes-gui` on a Linux machine without Pixman or
//! with an old xkbcommon. The daemon reads it from a GUI host's standard
//! error, and `devlanes doctor` from `devlanes-gui version`, so both name the
//! library the same way. glibc's `ld.so` writes these lines in English
//! whatever the locale, since it runs before any translation is loaded.

/// The exit status of glibc's `ld.so` when it cannot start a program.
pub const LOADER_FAILED: i32 = 127;

/// A library the loader could not use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoaderFailure {
    /// No file of that name, such as `libpixman-1.so.0`; empty when the
    /// loader failed without naming it.
    Missing(String),
    /// The library is older than the one the program was built against: its
    /// file name and the symbol version it lacks, such as `libxkbcommon.so.0`
    /// and `V_1.0.0`.
    TooOld { library: String, version: String },
}

impl LoaderFailure {
    /// The word in JSON data: `missing` or `too_old`.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Missing(_) => "missing",
            Self::TooOld { .. } => "too_old",
        }
    }

    /// The library's file name, empty when the loader named none.
    pub fn library(&self) -> &str {
        match self {
            Self::Missing(library) | Self::TooOld { library, .. } => library,
        }
    }
}

/// What the loader could not use, from a program's `stderr` and exit code:
/// `PROGRAM: error while loading shared libraries: LIBRARY: cannot open
/// shared object file: ...` for a missing library, ``PROGRAM:
/// /path/LIBRARY: version `NAME' not found (required by PROGRAM)`` for one
/// that is too old, and exit status [`LOADER_FAILED`] without either line
/// for a missing one it did not name. `None` for any other failure.
pub fn loader_failure(stderr: &str, exit_code: Option<i32>) -> Option<LoaderFailure> {
    if let Some((_, rest)) = stderr.split_once("error while loading shared libraries: ") {
        let (library, _) = rest.split_once(':')?;
        let library = library.trim();
        return (!library.is_empty()).then(|| LoaderFailure::Missing(library.to_owned()));
    }
    if let Some((before, rest)) = stderr.split_once(": version `") {
        let (version, _) = rest.split_once("' not found")?;
        let path = before.rsplit(": ").next()?.trim();
        let library = path.rsplit('/').next().unwrap_or(path);
        return (!library.is_empty() && !version.is_empty()).then(|| LoaderFailure::TooOld {
            library: library.to_owned(),
            version: version.to_owned(),
        });
    }
    (exit_code == Some(LOADER_FAILED)).then(|| LoaderFailure::Missing(String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both loader messages name the library and what is wrong with it, the
    /// loader's exit status alone means one it did not name, and any other
    /// failure names none.
    #[test]
    fn the_loaders_messages_name_the_library() {
        let missing = "/usr/local/bin/devlanes-gui: error while loading shared libraries: libpixman-1.so.0: cannot open shared object file: No such file or directory\n";
        let old = "/usr/local/bin/devlanes-gui: /lib/x86_64-linux-gnu/libxkbcommon.so.0: version `V_1.0.0' not found (required by /usr/local/bin/devlanes-gui)\n";
        assert_eq!(
            loader_failure(missing, Some(127)),
            Some(LoaderFailure::Missing("libpixman-1.so.0".into()))
        );
        assert_eq!(
            loader_failure(old, Some(1)),
            Some(LoaderFailure::TooOld {
                library: "libxkbcommon.so.0".into(),
                version: "V_1.0.0".into()
            })
        );
        assert_eq!(
            loader_failure("", Some(127)),
            Some(LoaderFailure::Missing(String::new()))
        );
        assert_eq!(
            loader_failure("devlanes-gui: unknown GUI backend\n", Some(2)),
            None
        );
    }
}
