//! What the dynamic loader says when it cannot start a program for lack of a
//! system library, as `devlanes-gui` on a Linux machine without Pixman or
//! with an old xkbcommon. The daemon reads it from a GUI host's standard
//! error, and `devlanes doctor` from `devlanes-gui version`, so both name the
//! library the same way.

/// What is wrong with the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryProblem {
    /// The loader found no file of that name.
    Missing,
    /// The file lacks a symbol version the program needs: the library is
    /// older than the one the program was built against.
    TooOld,
}

impl LibraryProblem {
    /// The word in JSON data: `missing` or `too_old`.
    pub fn word(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::TooOld => "too_old",
        }
    }
}

/// A library the loader could not use, by its file name, such as
/// `libpixman-1.so.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderFailure {
    pub library: String,
    pub problem: LibraryProblem,
}

/// The library glibc's loader names in `stderr` when it could not start a
/// program, or `None` for any other failure. It writes `PROGRAM: error while
/// loading shared libraries: LIBRARY: cannot open shared object file: ...`
/// for a missing one and ``PROGRAM: /path/LIBRARY: version `NAME' not found
/// (required by PROGRAM)`` for one that is too old.
pub fn loader_failure(stderr: &str) -> Option<LoaderFailure> {
    if let Some((_, rest)) = stderr.split_once("error while loading shared libraries: ") {
        let (library, _) = rest.split_once(':')?;
        return named(library, LibraryProblem::Missing);
    }
    let line = stderr
        .lines()
        .find(|line| line.contains(": version `") && line.contains("' not found"))?;
    let (before, _) = line.split_once(": version `")?;
    let path = before.rsplit(": ").next()?;
    let library = path.rsplit('/').next()?;
    named(library, LibraryProblem::TooOld)
}

/// `library` with `problem`, unless the name is empty.
fn named(library: &str, problem: LibraryProblem) -> Option<LoaderFailure> {
    let library = library.trim();
    (!library.is_empty()).then(|| LoaderFailure {
        library: library.to_owned(),
        problem,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both loader messages name the library and what is wrong with it; any
    /// other failure names none.
    #[test]
    fn the_loaders_messages_name_the_library() {
        let missing = "devlanes-gui: error while loading shared libraries: libpixman-1.so.0: cannot open shared object file: No such file or directory\n";
        let old = "devlanes-gui: /lib/x86_64-linux-gnu/libxkbcommon.so.0: version `V_0.5.0' not found (required by devlanes-gui)\n";
        let failure = |library: &str, problem| {
            Some(LoaderFailure {
                library: library.into(),
                problem,
            })
        };
        assert_eq!(
            loader_failure(missing),
            failure("libpixman-1.so.0", LibraryProblem::Missing)
        );
        assert_eq!(
            loader_failure(old),
            failure("libxkbcommon.so.0", LibraryProblem::TooOld)
        );
        assert_eq!(loader_failure("devlanes-gui: unknown GUI backend\n"), None);
    }
}
