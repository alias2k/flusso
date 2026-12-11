#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use super::*;

fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("flusso-folder-{}-{name}", std::process::id()));
    std::fs::remove_dir_all(&folder).ok();
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn a_bare_file_name_lies_in_the_current_folder() {
    assert_eq!(of(Path::new("flusso.toml")), Path::new("."));
    assert_eq!(of(Path::new("/config/flusso.toml")), Path::new("/config"));
}

#[test]
fn a_folder_that_is_not_there_is_named() {
    let folder = scratch("missing").join("gone");

    let error = check_readable(&folder.join("flusso.toml"))
        .unwrap_err()
        .to_string();

    assert!(error.contains(&folder.display().to_string()), "{error}");
    assert!(!error.contains("mount"), "{error}");
}

#[test]
fn the_images_folder_is_to_be_mounted() {
    if Path::new(IMAGE_FOLDER).exists() {
        return;
    }
    let error = check_readable(Path::new("/config/flusso.toml"))
        .unwrap_err()
        .to_string();

    assert!(error.contains("mount"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_folder_this_user_may_not_write_names_the_folder_and_the_user() {
    use std::os::unix::fs::PermissionsExt;

    let uid = rustix::process::getuid();
    if uid.is_root() {
        return;
    }
    let folder = scratch("read-only");
    assert_eq!(unwritable(&folder), None);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();

    let problem = unwritable(&folder).unwrap();

    assert!(problem.contains(&folder.display().to_string()), "{problem}");
    assert!(
        problem.contains(&format!("uid {}", uid.as_raw())),
        "{problem}"
    );
    assert!(
        problem.contains(r#"--user "$(id -u):$(id -g)""#),
        "{problem}"
    );
    assert!(check_readable(&folder.join("flusso.toml")).is_ok());
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A save writes beside the file a linked `flusso.toml` leads to.
#[cfg(unix)]
#[test]
fn a_linked_config_is_saved_in_the_folder_it_leads_to() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    if rustix::process::getuid().is_root() {
        return;
    }
    let folder = scratch("linked");
    let (link, target) = (folder.join("link"), folder.join("target"));
    std::fs::create_dir(&link).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("flusso.toml"), "").unwrap();
    let config = link.join("flusso.toml");
    symlink(target.join("flusso.toml"), &config).unwrap();
    let allow = |folder: &Path, mode| {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };

    allow(&link, 0o555);
    assert_eq!(crate::api::unsavable(&config), None);
    allow(&link, 0o755);
    allow(&target, 0o555);
    let problem = crate::api::unsavable(&config).unwrap();
    allow(&target, 0o755);

    let named = target.canonicalize().unwrap();
    assert!(problem.contains(&named.display().to_string()), "{problem}");
}
