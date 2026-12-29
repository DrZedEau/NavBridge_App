//! NavBridge's releases on GitHub: the newest one for this system, whether it
//! is newer than this NavBridge, and its download. curl does the talking.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, warn};

/// Where releases are, from Cargo.toml's repository.
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// This build's version, as `git describe` says it, and its commit, both from
/// build_kms.sh.
pub const VERSION: &str = match option_env!("NAVBRIDGE_VERSION") {
    Some(version) => version,
    None => "",
};
const COMMIT: &str = match option_env!("NAVBRIDGE_COMMIT") {
    Some(commit) => commit,
    None => "",
};
/// Tries of a download without a byte more, and the time between them: the
/// phone can lose its connection, or its Bluetooth, for a while.
const TRIES: u32 = 12;
const BETWEEN: Duration = Duration::from_secs(5);

/// A release's package for this system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Its tag, as "v0.4.0-beta".
    pub version: String,
    pub size: u64,
    sha256: String,
    url: String,
}

/// A release beside this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Newer,
    Same,
    /// This build has more than the release.
    Older,
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Comparison {
    status: String,
}

pub struct Releases {
    api: String,
}

impl Releases {
    /// GitHub's, or for development those another server lists as GitHub does.
    pub fn new(api: Option<String>) -> Self {
        Self {
            api: api.unwrap_or_else(|| {
                let project = REPOSITORY.trim_start_matches("https://github.com/");
                format!("https://api.github.com/repos/{project}")
            }),
        }
    }

    /// The newest release for this system, whether it is a beta or not.
    pub fn newest(&self) -> Result<Release, String> {
        let list = self.fetch("releases?per_page=30")?;
        let list: Vec<Listed> =
            serde_json::from_slice(&list).map_err(|e| format!("GitHub's list of releases: {e}"))?;
        let package = package()?;
        newest_of(list, &package).ok_or_else(|| format!("No release has {package} yet."))
    }

    /// Whether `release` is newer than this build, by their commits as GitHub
    /// has them. A build of a commit it does not have goes by its version.
    pub fn standing(&self, release: &Release) -> Result<Standing, String> {
        if !COMMIT.is_empty() {
            // The second page has the answer without every changed file.
            let path = format!(
                "compare/{COMMIT}...{}?per_page=1&page=2",
                release.version.replace('/', "%2F")
            );
            match self.fetch(&path) {
                Ok(answer) => {
                    let answer: Comparison = serde_json::from_slice(&answer)
                        .map_err(|e| format!("GitHub's comparison: {e}"))?;
                    return Ok(match answer.status.as_str() {
                        "identical" => Standing::Same,
                        "behind" => Standing::Older,
                        _ => Standing::Newer,
                    });
                }
                Err(e) if e == NOT_FOUND => debug!(COMMIT, "GitHub does not have this commit"),
                Err(e) => return Err(e),
            }
        }
        Ok(by_version(VERSION, &release.version))
    }

    fn curl(&self) -> Command {
        let mut curl = Command::new("curl");
        // -q, which comes first: without the account's own .curlrc.
        curl.args(["-q", "--silent", "--show-error", "--fail", "--location"])
            .args(["--connect-timeout", "20"]);
        if self.api.starts_with("https:") {
            curl.args(["--proto", "=https", "--proto-redir", "=https"]);
        }
        curl
    }

    fn fetch(&self, path: &str) -> Result<Vec<u8>, String> {
        let output = self
            .curl()
            .args(["--max-time", "60", "--max-filesize", "8000000"])
            .arg(format!("{}/{path}", self.api))
            .output()
            .map_err(|e| format!("curl: {e}"))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        debug!(%path, %error, "GitHub");
        Err(reason(&error))
    }

    /// Downloads a release's package to `file`, going on from what is there of
    /// it, and tells how far it is, in percent.
    pub fn download(
        &self,
        release: &Release,
        file: &Path,
        tell: &mut dyn FnMut(u8),
    ) -> Result<(), String> {
        let size = || fs::metadata(file).map_or(0, |file| file.len());
        let mut tries = 0;
        loop {
            let before = size();
            if before > release.size {
                fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))?;
            } else if before == release.size {
                break;
            }
            let mut curl = self
                .curl()
                // Given up once next to nothing comes.
                .args(["--speed-limit", "100", "--speed-time", "30"])
                .args(["--continue-at", "-", "--output"])
                .arg(file)
                .arg(&release.url)
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("curl: {e}"))?;
            let ended = loop {
                let ended = curl.try_wait().map_err(|e| format!("curl: {e}"))?;
                tell((size() * 100 / release.size.max(1)).min(100) as u8);
                if let Some(ended) = ended {
                    break ended;
                }
                thread::sleep(Duration::from_millis(300));
            };
            if ended.success() {
                if size() != release.size {
                    return Err("The package's size is not the release's.".into());
                }
                continue;
            }
            let output = curl.wait_with_output().map_err(|e| format!("curl: {e}"))?;
            let error = String::from_utf8_lossy(&output.stderr);
            warn!(%error, have = size(), of = release.size, "the download stopped");
            tries = if size() > before { 0 } else { tries + 1 };
            if tries >= TRIES {
                return Err(reason(&error));
            }
            thread::sleep(BETWEEN);
        }
        self.check(release, file)
    }

    /// Whether the package is the one GitHub lists.
    fn check(&self, release: &Release, file: &Path) -> Result<(), String> {
        let output = Command::new("sha256sum")
            .arg("--")
            .arg(file)
            .output()
            .map_err(|e| format!("sha256sum: {e}"))?;
        let sum = String::from_utf8_lossy(&output.stdout);
        if sum.split_whitespace().next() == Some(&release.sha256) {
            return Ok(());
        }
        // Not to go on from next time.
        let _ = fs::remove_file(file);
        Err("The package is damaged: its checksum is not the release's. Try again.".into())
    }
}

const NOT_FOUND: &str = "GitHub does not have it.";

/// What to say of curl's error.
fn reason(error: &str) -> String {
    let status = |code: &str| error.contains(&format!("error: {code}"));
    if status("404") {
        NOT_FOUND.into()
    } else if status("403") || status("429") {
        "GitHub takes no more requests from this connection for now. Try again in an hour.".into()
    } else {
        "GitHub cannot be reached. Check that the phone has internet.".into()
    }
}

fn newest_of(list: Vec<Listed>, package: &str) -> Option<Release> {
    list.into_iter()
        .filter(|listed| !listed.draft)
        .filter_map(|listed| {
            let asset = listed.assets.into_iter().find(|a| a.name == package)?;
            let sha256 = asset.digest?.strip_prefix("sha256:")?.to_string();
            let release = Release {
                version: listed.tag_name,
                size: asset.size,
                sha256,
                url: asset.browser_download_url,
            };
            // Written so that later dates sort later.
            Some((listed.published_at?, release))
        })
        .max_by(|(one, _), (other, _)| one.cmp(other))
        .map(|(_, release)| release)
}

/// By `git describe` alone: "v0.4.0-beta-5-g1a2b3c4" is five commits after
/// v0.4.0-beta. Any other version is taken as older than the release.
fn by_version(build: &str, release: &str) -> Standing {
    let build = build.trim_end_matches("-dirty");
    let Some(after) = build.strip_prefix(release) else {
        return Standing::Newer;
    };
    if after.is_empty() {
        return Standing::Same;
    }
    let commits = after
        .strip_prefix('-')
        .and_then(|after| after.split_once("-g"))
        .is_some_and(|(commits, _)| commits.parse::<u32>().is_ok());
    if commits {
        Standing::Older
    } else {
        Standing::Newer
    }
}

/// The package build_kms.sh makes for this system.
fn package() -> Result<String, String> {
    let system = fs::read_to_string("/etc/os-release").map_err(|e| format!("os-release: {e}"))?;
    let codename = system
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_CODENAME="))
        .ok_or("this system has no code name")?
        .trim_matches('"');
    // As Debian calls them.
    let architecture = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    Ok(format!("navbridge-{codename}-{architecture}.tar.gz"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Answer, Server};

    fn listed(tag: &str, published: &str, name: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","draft":false,"prerelease":true,"published_at":"{published}",
                "assets":[{{"name":"{name}","size":7,"digest":"sha256:ab",
                "browser_download_url":"https://example.com/{tag}"}}]}}"#
        )
    }

    #[test]
    fn the_newest_release_has_a_package_for_this_system() {
        let list = [
            listed("v0.4.0-beta", "2026-12-24T18:29:47Z", "trixie"),
            listed("v0.6.0", "2027-02-01T00:00:00Z", "bookworm"),
            listed("v0.5.0", "2027-01-01T00:00:00Z", "trixie"),
            r#"{"tag_name":"v0.7.0","draft":true,"assets":[]}"#.into(),
        ];
        let list: Vec<Listed> = serde_json::from_str(&format!("[{}]", list.join(","))).unwrap();
        let newest = newest_of(list, "trixie").unwrap();
        assert_eq!((newest.version.as_str(), newest.size), ("v0.5.0", 7));
        assert_eq!(newest.sha256, "ab");
        assert_eq!(newest_of(Vec::new(), "trixie"), None);
    }

    #[test]
    fn a_build_goes_by_its_version_when_github_does_not_have_its_commit() {
        for (build, standing) in [
            ("v0.4.0-beta", Standing::Same),
            ("v0.4.0-beta-dirty", Standing::Same),
            ("v0.4.0-beta-5-g1a2b3c4", Standing::Older),
            ("v0.4.0-beta-5-g1a2b3c4-dirty", Standing::Older),
            ("v0.3.0-beta-20-g0038f8b", Standing::Newer),
            ("0038f8b", Standing::Newer),
            ("", Standing::Newer),
        ] {
            assert_eq!(by_version(build, "v0.4.0-beta"), standing, "{build}");
        }
        // A beta comes before its release.
        assert_eq!(by_version("v0.4.0-beta", "v0.4.0"), Standing::Newer);
    }

    fn release_at(server: &Server, sha256: &str) -> Release {
        Release {
            version: "v1".into(),
            size: 7,
            sha256: sha256.into(),
            url: format!("http://{}/package", server.address),
        }
    }

    #[test]
    fn a_download_is_kept_only_if_it_is_the_release() {
        let server = Server::open("127.0.0.1:0".parse().unwrap(), |_| {
            let mut answer = Answer::status(200);
            answer.body = b"package".into();
            answer
        })
        .unwrap();
        let releases = Releases::new(Some(format!("http://{}", server.address)));
        let folder = std::env::temp_dir().join(format!("navbridge-release-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("package");
        let mut told = 0;
        // Of "package".
        let sum = "5f8f1a2f1ae01a3dcd5b0d4e8f1a8b9d";
        let damaged = releases.download(&release_at(&server, sum), &file, &mut |at| told = at);
        assert!(damaged.unwrap_err().contains("damaged"));
        assert!(!file.exists());
        assert_eq!(told, 100);
        let sum = Command::new("sh")
            .args(["-c", "printf package | sha256sum"])
            .output()
            .unwrap();
        let sum = String::from_utf8(sum.stdout).unwrap();
        let release = release_at(&server, sum.split(' ').next().unwrap());
        releases.download(&release, &file, &mut |_| {}).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"package");
        // Complete, it is not asked for again.
        drop(server);
        releases.download(&release, &file, &mut |_| {}).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_answer_that_is_no_list_says_why() {
        for (status, says) in [(404, NOT_FOUND), (403, "an hour"), (500, "internet")] {
            let server = Server::open("127.0.0.1:0".parse().unwrap(), move |_| {
                Answer::status(status)
            })
            .unwrap();
            let releases = Releases::new(Some(format!("http://{}", server.address)));
            assert!(releases.newest().unwrap_err().contains(says), "{status}");
        }
    }
}
