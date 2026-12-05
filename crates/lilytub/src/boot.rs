//! Start-up: locating the data directory and loading the Scheme runtime.

use std::path::{Path, PathBuf};

use lilytub_scheme::{R, Value, defvar, eval, module};

fn is_data_dir(dir: &Path) -> bool {
    dir.join("scm/lily/lily.scm").is_file()
}

/// Finds the directory holding `scm/`, `ly/`, `fonts/` and `ps/`.
///
/// Order: `$LILYTUB_DATADIR`, `../share/lilytub` relative to the
/// executable (after resolving symlinks), the source tree this binary was
/// built from, then (with the `embedded-data` feature) the copy of the
/// data compiled into the binary, extracted to the user's cache directory.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LILYTUB_DATADIR").map(PathBuf::from) {
        return if is_data_dir(&dir) { Some(dir) } else { None };
    }
    // Resolving symlinks makes a link to the binary (as package managers
    // put in their `bin`) find the data of the installation it points to.
    if let Ok(exe) = std::env::current_exe().and_then(lilytub_scheme::canonicalize)
        && let Some(prefix) = exe.parent().and_then(Path::parent)
    {
        let dir = prefix.join("share/lilytub");
        if is_data_dir(&dir) {
            return Some(dir);
        }
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    if is_data_dir(&dev) {
        return lilytub_scheme::canonicalize(dev).ok();
    }
    #[cfg(feature = "embedded-data")]
    if let Some(dir) = embedded::extract() {
        return Some(dir);
    }
    None
}

/// Writes the data files compiled into the binary (`scm/`, `ly/`,
/// `fonts/` and `ps/`) to `dir`, creating it if needed, so that a program
/// that depends on this crate can install them where [`data_dir`] finds
/// them, e.g. as `../share/lilytub` next to its binary, or in a directory
/// it then passes as `$LILYTUB_DATADIR`.
///
/// Existing files with the same names are overwritten; other files in
/// `dir` are left alone, so pass an empty or new directory to get exactly
/// this build's data.
#[cfg(feature = "embedded-data")]
pub fn write_data(dir: &Path) -> std::io::Result<()> {
    embedded::write_all(dir)
}

#[cfg(feature = "embedded-data")]
mod embedded {
    use std::path::{Path, PathBuf};

    include!(concat!(env!("OUT_DIR"), "/embedded_data.rs"));

    /// The per-user cache directory, following each platform's convention.
    fn cache_root() -> Option<PathBuf> {
        let env_dir = |name| std::env::var_os(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
        if cfg!(windows) {
            env_dir("LOCALAPPDATA")
        } else if cfg!(target_os = "macos") {
            env_dir("HOME").map(|home| home.join("Library/Caches"))
        } else {
            env_dir("XDG_CACHE_HOME").or_else(|| env_dir("HOME").map(|home| home.join(".cache")))
        }
    }

    /// Returns the extracted copy of the embedded data, writing it first
    /// if this build's copy is not there yet.  The directory name includes
    /// a hash of the contents, so builds with different data don't share
    /// one; it is filled under a temporary name and renamed into place, so
    /// concurrent runs never see a partial tree.
    pub fn extract() -> Option<PathBuf> {
        let parent = cache_root().unwrap_or_else(std::env::temp_dir).join("lilytub");
        let dir = parent.join(format!("data-{}-{HASH}", env!("CARGO_PKG_VERSION")));
        if super::is_data_dir(&dir) {
            return Some(dir);
        }
        let tmp = parent.join(format!(".data-{HASH}-{}.tmp", lilytub_scheme::process_id()));
        let written = write_all(&tmp);
        let renamed = written.and_then(|()| std::fs::rename(&tmp, &dir));
        if renamed.is_err() {
            // Another process may have won the race; its copy is as good.
            let _ = std::fs::remove_dir_all(&tmp);
        }
        super::is_data_dir(&dir).then_some(dir)
    }

    pub(super) fn write_all(root: &Path) -> std::io::Result<()> {
        for (rel, contents) in FILES {
            let path = root.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, contents)?;
        }
        Ok(())
    }
}

/// Sets up the engine (search paths and the `ly:` procedures) without
/// loading any Scheme code.  Must run on the interpreter thread.
pub fn init_engine(data_dir: &Path) -> R<()> {
    let datadir = data_dir.to_string_lossy().into_owned();
    crate::program_option::set_datadir(&datadir);
    crate::file_path::setup(&datadir);
    crate::ly::init();
    defvar("%lilytub-datadir", Value::str(&datadir));
    eval::set_load_path(&[data_dir.join("scm").to_string_lossy().into_owned()]);
    Ok(())
}

/// Initialises the engine and loads `lily.scm`, which in turn loads the
/// rest of the Scheme runtime.  Must run on the interpreter thread.
pub fn init(data_dir: &Path) -> R<()> {
    init_engine(data_dir)?;
    // Upstream creates the (lily) module from C++ and loads lily.scm into it.
    let lily = crate::scm::lily_module();
    let saved = module::set_current_module(lily);
    let result = match eval::search_load_path("lily/lily") {
        Some(path) => eval::load_file(&path).map(|_| ()),
        None => lilytub_scheme::error::misc("lilytub", "cannot find lily/lily.scm in ~S", &[Value::str(&data_dir.to_string_lossy())]),
    };
    module::set_current_module(saved);
    result
}
