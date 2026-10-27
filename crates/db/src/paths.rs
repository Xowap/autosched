//! Where Autosched keeps its files.
//!
//! The database path is *not* a setting: it has to be known before the
//! database can be opened, so it is a default (`~/.local/share/autosched/autosched.db`)
//! that the composition root overrides with `--db` / `AUTOSCHED_DB`
//! (`docs/spec/00-overview.md` §Configuration).

use std::path::{Path, PathBuf};

/// The SQLite database file when neither `--db` nor `AUTOSCHED_DB` is given.
pub const DEFAULT_DATABASE: &str = "~/.local/share/autosched/autosched.db";

/// The database file of the default path, with `~` expanded against `home`.
pub fn default_database_path(home: &Path) -> PathBuf {
    expand_path(DEFAULT_DATABASE, home)
}

/// Expand a leading `~` against `home`.
pub fn expand_path(path: &str, home: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_is_expanded_against_the_injected_home() {
        let home = Path::new("/home/remy");
        assert_eq!(
            expand_path("~/.config/autosched", home),
            PathBuf::from("/home/remy/.config/autosched")
        );
        assert_eq!(expand_path("~", home), home);
        assert_eq!(
            expand_path("/etc/autosched.toml", home),
            PathBuf::from("/etc/autosched.toml")
        );
        assert_eq!(
            expand_path("relative.toml", home),
            PathBuf::from("relative.toml")
        );
    }

    #[test]
    fn the_default_database_lives_under_the_home_directory() {
        assert_eq!(
            default_database_path(Path::new("/home/remy")),
            PathBuf::from("/home/remy/.local/share/autosched/autosched.db")
        );
    }
}
