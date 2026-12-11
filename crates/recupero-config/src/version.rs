//! The version of a build, as the worker reports it in `status.json` and the
//! UI shows it below its menu.

/// The version of this build: `RECUPERO_VERSION` at compile time, which
/// the image workflows set from their inputs (`0.1.0` for a release,
/// `edge (<short commit>)` for an edge build), or the crate's version with
/// `-dev` when it is not set. Never the time of the build.
pub const VERSION: &str = match option_env!("RECUPERO_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// Longest version that is shown.
pub const MAX_VERSION_LEN: usize = 64;

/// `version`, if it can be shown as it is: printable ASCII and spaces, at
/// most [`MAX_VERSION_LEN`] bytes, not blank.
#[must_use]
pub fn shown_version(version: &str) -> Option<&str> {
    (!version.trim().is_empty()
        && version.len() <= MAX_VERSION_LEN
        && version.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    .then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_version_can_be_shown() {
        // Act
        let shown = shown_version(VERSION);

        // Assert
        assert_eq!(shown, Some(VERSION));
        if option_env!("RECUPERO_VERSION").is_none_or(str::is_empty) {
            assert_eq!(VERSION, concat!(env!("CARGO_PKG_VERSION"), "-dev"));
        } else {
            assert_eq!(Some(VERSION), option_env!("RECUPERO_VERSION"));
        }
    }

    #[test]
    fn only_short_printable_versions_are_shown() {
        for ok in ["0.1.0", "0.1.0-rc.1", "edge (fd52d75)", "0.1.0-dev"] {
            assert_eq!(shown_version(ok), Some(ok));
        }
        let longest = "1".repeat(MAX_VERSION_LEN);
        assert_eq!(shown_version(&longest), Some(longest.as_str()));
        let long = "1".repeat(MAX_VERSION_LEN + 1);
        for bad in ["", "  ", "0.1.0\n", "0.1\u{7f}", "0.1.0\u{e9}", &long] {
            assert_eq!(shown_version(bad), None, "{bad:?}");
        }
    }
}
