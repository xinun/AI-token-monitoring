use semver::Version;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[derive(Debug, Default)]
pub(crate) struct CleanupReport {
    pub removed_files: usize,
    pub removed_dirs: usize,
}

fn plain(metadata: &Metadata) -> bool {
    !metadata.file_type().is_symlink()
        && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

// Keep the directory itself open without delete sharing while examining its
// children, so the checked path cannot be renamed or replaced with a junction.
fn open_directory(path: &Path) -> io::Result<File> {
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_dir() || !plain(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a plain directory",
        ));
    }
    Ok(handle)
}

fn version_for_dir(name: &str, app_name: &str) -> Option<Version> {
    let rest = name.strip_prefix(app_name)?.strip_prefix('-')?;
    let (version, suffix) = rest.split_once("-updater-")?;
    if suffix.len() != 6 || !suffix.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let parsed = Version::parse(version).ok()?;
    if !parsed.pre.is_empty() || !parsed.build.is_empty() || parsed.to_string() != version {
        return None;
    }
    Some(parsed)
}

// Writable access rejects mapped/running executables. Sharing only deletion
// lets us remove the file while keeping this handle open and prevents another
// process opening it for execution between the lock check and deletion.
fn remove_installer(path: &Path) -> io::Result<()> {
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_file() || !plain(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a plain installer file",
        ));
    }
    fs::remove_file(path)?;
    drop(handle);
    Ok(())
}

// Only the updater's exact legacy layout is eligible. Never recursively delete
// a directory: unexpected files/subdirectories make the whole candidate skip.
pub(crate) fn cleanup(root: &Path, app_name: &str, current: &Version) -> io::Result<CleanupReport> {
    if !root.is_absolute()
        || app_name.is_empty()
        || app_name == "."
        || app_name == ".."
        || app_name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid cleanup root or app name",
        ));
    }
    let _root_guard = open_directory(root)?;
    let root = root.canonicalize()?;
    if root.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Temporary root cannot be a volume root",
        ));
    }
    let mut report = CleanupReport::default();
    for entry in fs::read_dir(&root)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(version) = version_for_dir(name, app_name) else {
            continue;
        };
        if &version > current {
            continue;
        }
        let directory = entry.path();
        let Ok(directory_guard) = open_directory(&directory) else {
            continue;
        };
        if directory
            .canonicalize()
            .ok()
            .as_deref()
            .and_then(Path::parent)
            != Some(root.as_path())
        {
            continue;
        }
        let Ok(mut contents) = fs::read_dir(&directory) else {
            continue;
        };
        let first = contents.next();
        if contents.next().is_some() {
            continue;
        }
        match first {
            Some(Ok(file)) => {
                let expected = format!("{app_name}-{version}-installer.exe");
                if file.file_name() != std::ffi::OsStr::new(&expected) {
                    continue;
                }
                let installer = file.path();
                if installer
                    .canonicalize()
                    .ok()
                    .as_deref()
                    .and_then(Path::parent)
                    != Some(directory.as_path())
                {
                    continue;
                }
                if remove_installer(&installer).is_err() {
                    continue;
                }
                report.removed_files += 1;
            }
            Some(Err(_)) => continue,
            None => (),
        }
        drop(contents);
        drop(directory_guard);
        if fs::remove_dir(&directory).is_ok() {
            report.removed_dirs += 1;
        }
    }
    Ok(report)
}

#[cfg(test)]
#[path = "update_cleanup_tests.rs"]
mod tests;
