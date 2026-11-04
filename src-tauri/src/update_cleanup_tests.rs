use super::*;
use std::{
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const APP: &str = "AI Token";
static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let base = std::env::var_os("AI_TOKEN_CLEANUP_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let serial = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = base.join(format!(
            "ai-token-cleanup-test-{}-{time}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(root.parent(), Some(base.as_path()));
        Self { base, root }
    }

    fn installer(&self, version: &str, suffix: &str) -> (PathBuf, PathBuf) {
        let directory = self.root.join(format!("{APP}-{version}-updater-{suffix}"));
        fs::create_dir(&directory).unwrap();
        let installer = directory.join(format!("{APP}-{version}-installer.exe"));
        fs::write(&installer, b"MZ cleanup fixture").unwrap();
        (directory, installer)
    }

    fn junction(&self, link: &Path, target: &Path) {
        assert!(link.is_absolute() && target.is_absolute());
        assert!(link.starts_with(&self.root) && target.starts_with(&self.root));
        assert_eq!(
            link.parent().unwrap().canonicalize().unwrap(),
            link.parent().unwrap()
        );
        assert!(target.canonicalize().unwrap().starts_with(&self.root));
        let result = Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "Could not create fixture junction: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!plain(&fs::symlink_metadata(link).unwrap()));
    }
}

// Remove only the fixture that this test created. Reparse points are removed
// as links, never traversed; every real directory must stay under that root.
fn remove_fixture_tree(path: &Path, root: &Path) -> io::Result<()> {
    if !path.starts_with(root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Outside fixture",
        ));
    }
    let metadata = fs::symlink_metadata(path)?;
    if !plain(&metadata) {
        return fs::remove_dir(path).or_else(|_| fs::remove_file(path));
    }
    if metadata.is_dir() {
        if !path.canonicalize()?.starts_with(root) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Linked fixture directory",
            ));
        }
        for entry in fs::read_dir(path)? {
            remove_fixture_tree(&entry?.path(), root)?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.root.parent() != Some(self.base.as_path()) {
            return;
        }
        if !self
            .root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ai-token-cleanup-test-")
        {
            return;
        }
        if !fs::symlink_metadata(&self.root).is_ok_and(|m| m.is_dir() && plain(&m)) {
            return;
        }
        if self.root.canonicalize().ok().as_deref() != Some(self.root.as_path()) {
            return;
        }
        let _ = remove_fixture_tree(&self.root, &self.root);
    }
}

fn current() -> Version {
    Version::parse("0.3.5").unwrap()
}

#[test]
fn removes_older_and_current_installers_and_empty_updater_folders() {
    let fixture = Fixture::new();
    let (older, _) = fixture.installer("0.3.4", "Ab12Cd");
    let (same, _) = fixture.installer("0.3.5", "Ef34Gh");
    let empty = fixture.root.join("AI Token-0.3.3-updater-Ij56Kl");
    fs::create_dir(&empty).unwrap();
    let report = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((report.removed_files, report.removed_dirs), (2, 3));
    assert!(!older.exists() && !same.exists() && !empty.exists());
    let repeat = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((repeat.removed_files, repeat.removed_dirs), (0, 0));
}

#[test]
fn preserves_newer_unrelated_malformed_and_mixed_content_folders() {
    let fixture = Fixture::new();
    let (_, future) = fixture.installer("0.3.6", "Ab12Cd");
    let (mixed, mixed_installer) = fixture.installer("0.3.4", "Ef34Gh");
    fs::write(mixed.join("keep.txt"), b"unrelated data").unwrap();
    let (nested, nested_installer) = fixture.installer("0.3.4", "Ij56Kl");
    fs::create_dir(nested.join("keep-folder")).unwrap();
    let wrong = fixture.root.join("AI Token-0.3.4-updater-Mn78Op");
    fs::create_dir(&wrong).unwrap();
    fs::write(
        wrong.join("AI Token-0.3.3-installer.exe"),
        b"MZ wrong version",
    )
    .unwrap();
    let names = [
        "Other App-0.3.4-updater-Ab12Cd",
        "AI Token-00.3.4-updater-Ab12Cd",
        "AI Token-0.3.4-beta-updater-Ab12Cd",
        "AI Token-0.3.4+local-updater-Ab12Cd",
        "AI Token-0.3.4-updater-Ab12C",
        "AI Token-0.3.4-updater-Ab12Cd7",
        "AI Token-0.3.4-updater-Ab_2Cd",
        "AI Token-0.3.4-updater-Ab12Cd-extra",
    ];
    for name in names {
        fs::create_dir(fixture.root.join(name)).unwrap();
    }
    let report = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((report.removed_files, report.removed_dirs), (0, 0));
    assert!(future.is_file() && mixed_installer.is_file() && nested_installer.is_file());
    assert!(mixed.join("keep.txt").is_file() && nested.join("keep-folder").is_dir());
    assert!(wrong.join("AI Token-0.3.3-installer.exe").is_file());
    for name in names {
        assert!(
            fixture.root.join(name).is_dir(),
            "Removed unrelated folder: {name}"
        );
    }
}

#[test]
fn skips_a_locked_installer_and_retries_on_a_later_cleanup() {
    let fixture = Fixture::new();
    let (directory, installer) = fixture.installer("0.3.4", "Ab12Cd");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&installer)
        .unwrap();
    let report = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((report.removed_files, report.removed_dirs), (0, 0));
    assert!(directory.is_dir() && installer.is_file());
    drop(lock);
    let retry = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((retry.removed_files, retry.removed_dirs), (1, 1));
    assert!(!directory.exists());
}

#[test]
fn skips_a_junction_candidate_without_touching_its_target() {
    let fixture = Fixture::new();
    let target = fixture.root.join("junction-target");
    fs::create_dir(&target).unwrap();
    let target_installer = target.join("AI Token-0.3.4-installer.exe");
    fs::write(&target_installer, b"MZ must remain").unwrap();
    let link = fixture.root.join("AI Token-0.3.4-updater-Ab12Cd");
    fixture.junction(&link, &target);
    let report = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((report.removed_files, report.removed_dirs), (0, 0));
    assert!(fs::symlink_metadata(&link).is_ok() && target_installer.is_file());
}

#[test]
fn rejects_a_reparse_temp_root_without_following_it() {
    let fixture = Fixture::new();
    let target = fixture.root.join("actual-temp");
    fs::create_dir(&target).unwrap();
    let directory = target.join("AI Token-0.3.4-updater-Ab12Cd");
    fs::create_dir(&directory).unwrap();
    let installer = directory.join("AI Token-0.3.4-installer.exe");
    fs::write(&installer, b"MZ must remain").unwrap();
    let link = fixture.root.join("temp-alias");
    fixture.junction(&link, &target);
    assert!(cleanup(&link, APP, &current()).is_err());
    assert!(installer.is_file() && fs::symlink_metadata(&link).is_ok());
}

#[test]
fn skips_a_reparse_installer_path_and_preserves_target_contents() {
    let fixture = Fixture::new();
    let target = fixture.root.join("installer-link-target");
    fs::create_dir(&target).unwrap();
    let sentinel = target.join("keep.txt");
    fs::write(&sentinel, b"unrelated data").unwrap();
    let directory = fixture.root.join("AI Token-0.3.4-updater-Ab12Cd");
    fs::create_dir(&directory).unwrap();
    let link = directory.join("AI Token-0.3.4-installer.exe");
    fixture.junction(&link, &target);
    let report = cleanup(&fixture.root, APP, &current()).unwrap();
    assert_eq!((report.removed_files, report.removed_dirs), (0, 0));
    assert!(sentinel.is_file() && fs::symlink_metadata(&link).is_ok());
}

#[test]
fn writable_probe_rejects_the_running_test_executable_without_deleting_it() {
    let executable = std::env::current_exe().unwrap();
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&executable);
    assert!(
        probe.is_err(),
        "The active-image write guard must reject a running executable"
    );
    assert!(executable.is_file());
}
