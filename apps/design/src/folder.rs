//! The project's folder, the one that holds the `flusso.toml`: whether the
//! designer can read it, and whether it can save there.
//!
//! The designer's image edits a folder mounted from the host, so the usual
//! problems are a mount that isn't there and one another user owns. The
//! messages say what to change.

use std::path::Path;

use anyhow::anyhow;

/// Where the designer's image looks for the project.
const IMAGE_FOLDER: &str = "/config";

/// The folder `config_path` lies in: the current one for a bare file name,
/// whose parent is empty rather than absent.
pub(crate) fn of(config_path: &Path) -> &Path {
    match config_path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

/// `folder` as a message names it: in full, wherever the designer started.
fn shown(folder: &Path) -> String {
    let full = std::path::absolute(folder);
    full.as_deref().unwrap_or(folder).display().to_string()
}

/// Check that the folder of `config_path` can be read.
///
/// # Errors
///
/// When it is missing, isn't a folder, or can't be listed.
pub(crate) fn check_readable(config_path: &Path) -> anyhow::Result<()> {
    let folder = of(config_path);
    let Err(error) = std::fs::read_dir(folder) else {
        return Ok(());
    };
    let mount = if folder == Path::new(IMAGE_FOLDER) {
        "; mount the project's folder there (docker run -v \"$PWD:/config\" …)"
    } else {
        ""
    };
    Err(anyhow!(
        "the project's folder {} can't be read: {error}{mount}",
        shown(folder)
    ))
}

/// Why nothing can be saved in `folder`; `None` when something can.
#[cfg(unix)]
pub(crate) fn unwritable(folder: &Path) -> Option<String> {
    use rustix::fs::{Access, access};

    let error = access(folder, Access::WRITE_OK | Access::EXEC_OK).err()?;
    let folder = shown(folder);
    let why = match error {
        rustix::io::Errno::ROFS => "it is mounted read-only".to_owned(),
        rustix::io::Errno::ACCESS => format!(
            "it runs as uid {}, which may not write there. Run it as the folder's owner \
             (a container: with --user \"$(id -u):$(id -g)\")",
            rustix::process::getuid().as_raw()
        ),
        other => std::io::Error::from(other).to_string(),
    };
    Some(format!("the designer can't save in {folder}: {why}"))
}

/// Elsewhere only a save that fails can tell.
#[cfg(not(unix))]
pub(crate) fn unwritable(_folder: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests;
