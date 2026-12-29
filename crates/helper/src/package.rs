//! A NavBridge archive that the phone sends, for a car without internet: it is
//! kept here as it comes, and looked at before anything offers to install it.
//! The helper has this folder for itself; what installs the archive, as root,
//! takes it from there and looks again.

use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use tracing::{debug, warn};

/// systemd makes it for the helper, its CacheDirectory.
const FOLDER: &str = "/var/cache/navbridge-helper";
/// Whole, and looked at.
const READY: &str = "ready.tar.gz";
/// To be installed: the page asked for it.
const CHOSEN: &str = "install.tar.gz";
/// The parts without which the page could not install it, or NavBridge would
/// have no such page afterwards.
const NEEDED: [&str; 2] = [
    "navbridge/scripts/install_systemd.sh",
    "navbridge/bin/navbridge-helper",
];
const INFO: &str = "navbridge/release.info";

/// The folder with the archive.
pub struct Sent {
    folder: PathBuf,
}

impl Sent {
    pub fn new() -> Self {
        Self::at(env::var_os("CACHE_DIRECTORY").map_or_else(|| FOLDER.into(), PathBuf::from))
    }

    pub fn at(folder: PathBuf) -> Self {
        Self { folder }
    }

    fn part(&self, number: u64) -> PathBuf {
        self.folder.join(format!("{number}.part"))
    }

    /// Without anything that came before.
    pub fn clear(&self) {
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            if let Err(e) = fs::remove_file(entry.path()) {
                warn!(%e, file = %entry.path().display(), "could not remove it");
            }
        }
    }

    /// Keeps what comes, for as long as `goes_on` with how much that is. The
    /// file is its own, as a newer one may come at the same time.
    pub fn receive(
        &self,
        number: u64,
        from: &mut dyn Read,
        goes_on: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let part = self.part(number);
        let received = fs::create_dir_all(&self.folder)
            .and_then(|()| File::create(&part))
            .map_err(|e| kept(&e))
            .and_then(|mut file| {
                let mut buffer = vec![0; 64 * 1024];
                let mut have = 0;
                loop {
                    let count = match from.read(&mut buffer) {
                        Ok(0) => return file.sync_all().map_err(|e| kept(&e)),
                        Ok(count) => count,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            debug!(%e, have, "the phone's file");
                            return Err("The file did not arrive whole. Send it again.".into());
                        }
                    };
                    file.write_all(&buffer[..count]).map_err(|e| kept(&e))?;
                    have += count as u64;
                    if !goes_on(have) {
                        return Err("It is no longer wanted.".into());
                    }
                }
            });
        if received.is_err() {
            self.drop_part(number);
        }
        received
    }

    pub fn drop_part(&self, number: u64) {
        let _ = fs::remove_file(self.part(number));
    }

    /// Looks at what came, and says its version.
    pub fn look(&self, number: u64) -> Result<String, String> {
        version_in(&self.part(number)).inspect_err(|_| self.drop_part(number))
    }

    /// From now on this is the archive to install.
    pub fn keep(&self, number: u64) -> Result<(), String> {
        fs::rename(self.part(number), self.folder.join(READY)).map_err(|e| kept(&e))
    }

    /// Leaves it for the update's service, which starts next.
    pub fn choose(&self) -> Result<(), String> {
        fs::rename(self.folder.join(READY), self.folder.join(CHOSEN))
            .map_err(|_| "The file is gone. Send it again.".into())
    }

    /// Back to not chosen, as the service did not start.
    pub fn unchoose(&self) {
        let _ = fs::rename(self.folder.join(CHOSEN), self.folder.join(READY));
    }

    /// The update's service takes the archive that was chosen, if one was, to
    /// `file`, where only root can change it. It is then gone from here, so that
    /// a later update does not find it.
    pub fn take(&self, file: &Path) -> Option<Result<(), String>> {
        use std::os::unix::fs::OpenOptionsExt;
        let chosen = self.folder.join(CHOSEN);
        fs::symlink_metadata(&chosen).ok()?;
        let taken = File::options()
            .read(true)
            // The folder is not root's: a file, and nothing that leads elsewhere.
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&chosen)
            .and_then(|mut from| {
                if !from.metadata()?.is_file() {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                let mut to = File::create(file)?;
                io::copy(&mut from, &mut to)?;
                to.sync_all()
            });
        let _ = fs::remove_file(&chosen);
        Some(taken.map_err(|e| kept(&e)))
    }
}

fn kept(e: &io::Error) -> String {
    warn!(%e, "could not keep the phone's file");
    if e.kind() == io::ErrorKind::StorageFull {
        "The Pi has no room for the file.".into()
    } else {
        "NavBridge could not keep the file.".into()
    }
}

/// The version of a NavBridge archive that can be installed here, or why it
/// cannot. An archive that is cut short or damaged is none.
pub fn version_in(archive: &Path) -> Result<String, String> {
    const NONE: &str = "This is no NavBridge archive, or it is damaged.";
    let tar = |what: &str, more: &[&str]| {
        let output = Command::new("tar")
            .env("LC_ALL", "C")
            .arg(what)
            .arg(archive)
            .args(more)
            .output()
            .map_err(|e| format!("tar: {e}"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        debug!(error = %String::from_utf8_lossy(&output.stderr), "tar");
        Err(NONE.to_string())
    };
    let files = tar("-tf", &[])?;
    let has = |name: &str| files.lines().any(|file| file == name);
    if !has(INFO) {
        return Err(NONE.into());
    }
    let info = tar("-xOf", &[INFO])?;
    let said = |name: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_default()
    };
    let (codename, architecture) = system()?;
    if (said("os_codename"), said("architecture")) != (codename.as_str(), architecture) {
        return Err(format!(
            "This archive is for another system. Get navbridge-{codename}-{architecture}.tar.gz."
        ));
    }
    if !NEEDED.iter().all(|name| has(name)) {
        return Err(
            "This version is too old to install from the page. Install it over SSH.".into(),
        );
    }
    // It shows on the page and on the car's screen. A build without git has none.
    let version: String = said("version")
        .chars()
        .filter(char::is_ascii_graphic)
        .take(40)
        .collect();
    Ok(if version.is_empty() {
        "an unknown version".into()
    } else {
        version
    })
}

/// This system's code name and architecture, as build_kms.sh writes them.
pub fn system() -> Result<(String, &'static str), String> {
    let system = fs::read_to_string("/etc/os-release").map_err(|e| format!("os-release: {e}"))?;
    let codename = system
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_CODENAME="))
        .ok_or("this system has no code name")?
        .trim_matches('"');
    // As Debian calls them.
    let architecture = match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    Ok((codename.into(), architecture))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A folder of its own for a test, gone with it.
    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            let folder = env::temp_dir().join(format!("navbridge-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// An archive with these files, and this release.info.
    pub(crate) fn archive(folder: &Path, files: &[&str], info: &str) -> Vec<u8> {
        let from = folder.join("from");
        let _ = fs::remove_dir_all(&from);
        for (file, text) in files.iter().map(|file| (*file, "x")).chain([(INFO, info)]) {
            let file = from.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let made = folder.join("made.tar.gz");
        let tar = Command::new("tar")
            .arg("-czf")
            .arg(&made)
            .arg("-C")
            .arg(&from)
            .arg("navbridge")
            .status()
            .unwrap();
        assert!(tar.success());
        fs::read(made).unwrap()
    }

    pub(crate) fn good(folder: &Path, version: &str) -> Vec<u8> {
        let (codename, architecture) = system().unwrap();
        let info =
            format!("version={version}\nos_codename={codename}\narchitecture={architecture}\n");
        archive(folder, &NEEDED, &info)
    }

    #[test]
    fn only_a_whole_archive_for_this_system_has_a_version() {
        let folder = Folder::new("archive");
        let file = folder.0.join("sent");
        let version = |bytes: &[u8]| {
            fs::write(&file, bytes).unwrap();
            version_in(&file)
        };
        let whole = good(&folder.0, "v9.0-beta");
        assert_eq!(version(&whole).unwrap(), "v9.0-beta");
        // Android may have unpacked it to a plain tar archive.
        let plain = Command::new("gzip")
            .arg("-dc")
            .arg(folder.0.join("made.tar.gz"))
            .output()
            .unwrap();
        assert_eq!(version(&plain.stdout).unwrap(), "v9.0-beta");

        for none in [&whole[..whole.len() - 20], b"a picture", b""] {
            assert!(version(none).unwrap_err().contains("no NavBridge archive"));
        }
        let mut damaged = whole.clone();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0xff;
        assert!(version(&damaged).is_err());

        let other = archive(
            &folder.0,
            &NEEDED,
            "version=v9\nos_codename=buster\narchitecture=arm64\n",
        );
        assert!(version(&other).unwrap_err().contains("another system"));
        let (codename, architecture) = system().unwrap();
        let info = format!("os_codename={codename}\narchitecture={architecture}\n");
        let old = archive(&folder.0, &NEEDED[..1], &info);
        assert!(version(&old).unwrap_err().contains("too old"));
        let unnamed = archive(&folder.0, &NEEDED, &info);
        assert_eq!(version(&unnamed).unwrap(), "an unknown version");
    }

    #[test]
    fn an_archive_is_taken_once_and_only_when_chosen() {
        let folder = Folder::new("sent");
        let sent = Sent::at(folder.0.join("cache"));
        let taken = folder.0.join("taken");
        assert!(sent.take(&taken).is_none());
        sent.receive(1, &mut &b"archive"[..], &mut |_| true)
            .unwrap();
        sent.keep(1).unwrap();
        assert!(sent.take(&taken).is_none(), "nobody asked for it");
        sent.choose().unwrap();
        sent.unchoose();
        assert!(sent.take(&taken).is_none());
        sent.choose().unwrap();
        sent.take(&taken).unwrap().unwrap();
        assert_eq!(fs::read(&taken).unwrap(), b"archive");
        assert!(sent.take(&taken).is_none());
        assert!(sent.choose().unwrap_err().contains("gone"));
        // A link in its place leads root nowhere.
        std::os::unix::fs::symlink("/etc/hostname", folder.0.join("cache").join(CHOSEN)).unwrap();
        assert!(sent.take(&taken).unwrap().is_err());
        assert_eq!(fs::read(&taken).unwrap(), b"archive");
        assert!(sent.take(&taken).is_none());
    }

    #[test]
    fn what_does_not_arrive_leaves_nothing() {
        struct Lost(usize);
        impl Read for Lost {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.0 = self.0.checked_sub(1).ok_or(io::ErrorKind::UnexpectedEof)?;
                buffer[..10].fill(1);
                Ok(10)
            }
        }
        let folder = Folder::new("lost");
        let sent = Sent::at(folder.0.join("cache"));
        let there = || fs::read_dir(folder.0.join("cache")).unwrap().count();
        let mut have = 0;
        let lost = sent.receive(1, &mut Lost(3), &mut |now| {
            have = now;
            true
        });
        assert!(lost.unwrap_err().contains("whole"));
        assert_eq!((have, there()), (30, 0));
        assert!(sent.receive(2, &mut Lost(3), &mut |_| false).is_err());
        assert_eq!(there(), 0);
        sent.receive(3, &mut &b"x"[..], &mut |_| true).unwrap();
        assert!(sent.look(3).is_err());
        assert_eq!(there(), 0);
        sent.receive(4, &mut &b"x"[..], &mut |_| true).unwrap();
        sent.clear();
        assert_eq!(there(), 0);
    }
}
