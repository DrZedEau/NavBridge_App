//! Installs NavBridge, as root: navbridge-update.service runs
//! `navbridge-helper --install-update`. The settings page's helper, which has
//! no rights of its own, may only start that service. It installs the newest
//! release from GitHub, never one older than what runs; or, if the helper left
//! one, the archive that the phone sent, whatever its version. Nothing but the
//! phone vouches for that one: the page is for phones paired with the car alone.
//!
//! The version's own installer puts it in place. If NavBridge then does not
//! run as it should, what was there before comes back.

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::backend::Core;
use crate::package::{version_in, Sent};
use crate::progress::{Progress, Step};
use crate::releases::{Release, Releases, Standing};
use navbridge_common::ipc_client::IpcEvent;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

pub const SERVICE: &str = "navbridge-update.service";
/// How far it is, for the page: systemd keeps the folder until the next boot.
const STATUS: &str = "/run/navbridge-update/status.json";
/// The package, and what was installed before.
const FOLDER: &str = "/var/lib/navbridge-update";
const SERVICES: [&str; 3] = ["navbridge-core", "navbridge-ui", "navbridge-helper"];
/// NavBridge has started once it has run this long without a restart.
const STEADY: Duration = Duration::from_secs(10);
const START: Duration = Duration::from_secs(60);
/// Without the core, nothing says whether the car moves.
const WITHOUT_CORE: Duration = Duration::from_secs(15);

/// What is on the disk of a NavBridge, by folder: each entry that is its own.
const INSTALLED: [&str; 5] = [
    "opt",
    "etc/systemd/system",
    "etc/systemd/system/bluealsa.service.d",
    "etc/polkit-1/rules.d",
    "etc/udev/rules.d",
];
/// The settings too: a newer NavBridge may have written them its own way.
const SETTINGS: &str = "var/lib/navbridge/settings.toml";

#[derive(Serialize, Deserialize)]
struct Status {
    /// The process that writes it.
    pid: u32,
    #[serde(flatten)]
    progress: Progress,
}

/// How the last update since the boot goes or went, and when that was
/// written.
pub fn last() -> Option<(SystemTime, Progress)> {
    let written = fs::metadata(STATUS).ok()?.modified().ok()?;
    let status: Status = serde_json::from_slice(&fs::read(STATUS).ok()?).ok()?;
    let mut progress = status.progress;
    if progress.running() && !Path::new(&format!("/proc/{}", status.pid)).exists() {
        progress = Progress::failed(&progress.version, "The update was interrupted. Try again.");
    }
    Some((written, progress))
}

fn tell(progress: Progress) {
    let status = Status {
        pid: std::process::id(),
        progress,
    };
    // In one move, for a reader at any time.
    let new = format!("{STATUS}.new");
    let written = serde_json::to_vec(&status)
        .map_err(Into::into)
        .and_then(|status| fs::write(&new, status))
        .and_then(|()| fs::rename(&new, STATUS));
    if let Err(e) = written {
        warn!(%e, "could not say how the update goes");
    }
}

/// Installs the archive that the phone sent, or else finds, downloads, checks
/// and installs the newest release.
pub fn run(releases: &Releases, socket: String) -> Result<(), String> {
    tell(Progress::at("", Step::Starting));
    let mut version = String::new();
    let sent = Path::new(FOLDER).join("sent.tar.gz");
    let installed = if let Some(taken) = Sent::new().take(&sent) {
        taken.and_then(|()| version_in(&sent)).and_then(|found| {
            version = found;
            info!(%version, "the archive from the phone");
            install(&version, &sent, socket)
        })
    } else {
        newest(releases).and_then(|release| {
            version.clone_from(&release.version);
            let (package, marker) = download(releases, &release)?;
            install(&version, &package, socket)?;
            let _ = fs::remove_file(&package);
            let _ = fs::remove_file(&marker);
            Ok(())
        })
    };
    let _ = fs::remove_file(&sent);
    match &installed {
        Ok(()) => {
            info!(%version, "NavBridge is updated");
            tell(Progress::at(&version, Step::Done));
        }
        Err(e) => tell(Progress::failed(&version, e)),
    }
    installed
}

fn newest(releases: &Releases) -> Result<Release, String> {
    let release = releases.newest()?;
    match releases.standing(&release)? {
        Standing::Newer => Ok(release),
        Standing::Same | Standing::Older => Err(format!(
            "NavBridge already has everything in {}.",
            release.version
        )),
    }
}

/// Downloads the release. Its package stays, with the version beside it, until
/// it is installed: the next try then need not download it again.
fn download(releases: &Releases, release: &Release) -> Result<(PathBuf, PathBuf), String> {
    let version = &release.version;
    info!(%version, size = release.size, "downloading the release");
    let folder = Path::new(FOLDER);
    let package = folder.join("package.tar.gz");
    // Of another release, or whole of the one before.
    let marker = folder.join("package.version");
    if fs::read_to_string(&marker).ok().as_deref() != Some(version) {
        let _ = fs::remove_file(&package);
        fs::write(&marker, version).map_err(|e| format!("{}: {e}", marker.display()))?;
    }
    let mut last = None;
    releases.download(release, &package, &mut |percent| {
        if last.replace(percent) != Some(percent) {
            tell(Progress {
                percent: Some(percent),
                ..Progress::at(version, Step::Downloading)
            });
        }
    })?;
    Ok((package, marker))
}

fn install(version: &str, package: &Path, socket: String) -> Result<(), String> {
    tell(Progress::at(version, Step::Checking));
    let folder = Path::new(FOLDER);
    let unpacked = folder.join("unpacked");
    let _ = fs::remove_dir_all(&unpacked);
    fs::create_dir_all(&unpacked).map_err(|e| format!("{}: {e}", unpacked.display()))?;
    run_command(
        Command::new("tar")
            .args(["--no-same-owner", "-xf"])
            .arg(package)
            .arg("-C")
            .arg(&unpacked),
    )?;
    let installer = unpacked.join("navbridge/scripts/install_systemd.sh");
    if !installer.is_file() {
        return Err("The package has no installer.".into());
    }

    let (core, events) = Core::connect(socket.clone());
    wait_for_the_car(&core, &events, version);
    // From here to the end, a shutdown waits: half an installation is worse
    // than a late one.
    finish_before_stopping();
    tell(Progress::at(version, Step::Installing));
    let previous = folder.join("previous.tar");
    keep(Path::new("/"), &previous)?;
    info!(%version, "installing the release");
    let installed = run_command(Command::new("bash").arg(&installer).arg("--update"))
        .map_err(|e| format!("could not be installed: {}", e.trim_end_matches('.')))
        .and_then(|()| started(&socket));
    if let Err(e) = installed {
        warn!(%e, "the new version does not run: the one before comes back");
        let back = restore(&previous).and_then(|()| started(&socket));
        let _ = fs::remove_dir_all(&unpacked);
        return Err(match back {
            Ok(()) => format!("{version} {e}. The version before is back."),
            Err(again) => {
                warn!(%again, "and neither does the version before");
                format!("{version} {e}. Going back to the version before failed too.")
            }
        });
    }
    let _ = fs::remove_dir_all(&unpacked);
    Ok(())
}

/// NavBridge restarts, its reverse view included: not while the car moves.
fn wait_for_the_car(core: &Core, events: &Receiver<IpcEvent>, version: &str) {
    let asked = Instant::now();
    let mut told = false;
    loop {
        core.follow(events, Duration::from_millis(500));
        let gone = !core.connected() && asked.elapsed() > WITHOUT_CORE;
        if gone || (core.connected() && !core.moving()) {
            return;
        }
        if core.connected() && !told {
            told = true;
            info!("waiting until the car stands still");
            tell(Progress::at(version, Step::Waiting));
        }
    }
}

/// Makes SIGTERM do nothing. A handler, unlike ignoring it, does not pass to
/// the programs started.
fn finish_before_stopping() {
    extern "C" fn go_on(_: libc::c_int) {}
    // SAFETY: the handler does nothing, so it may run at any time.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            go_on as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
}

/// Runs it, its output in the journal, and gives its last line if it fails.
fn run_command(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{name}: {e}"))?;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        info!("{line}");
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    for line in errors.lines() {
        warn!("{line}");
    }
    if output.status.success() {
        return Ok(());
    }
    let last = errors.lines().rfind(|line| !line.trim().is_empty());
    Err(last.map_or_else(|| format!("{name} failed"), Into::into))
}

/// The files of the NavBridge under `root`, as paths from there.
fn installed_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for folder in INSTALLED {
        let Ok(entries) = fs::read_dir(root.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().contains("navbridge") {
                files.push(Path::new(folder).join(entry.file_name()));
            }
        }
    }
    if root.join(SETTINGS).exists() {
        files.push(SETTINGS.into());
    }
    files.sort();
    files
}

/// Keeps what is installed under `root` in `archive`.
fn keep(root: &Path, archive: &Path) -> Result<(), String> {
    let files = installed_files(root);
    run_command(
        Command::new("tar")
            .arg("-C")
            .arg(root)
            .arg("-cf")
            .arg(archive)
            .arg("--")
            .args(files),
    )
}

/// Puts it back under `root`, with its owners and rights. tar makes each file
/// anew, so one that runs is no obstacle.
fn put_back(root: &Path, archive: &Path) -> Result<(), String> {
    run_command(
        Command::new("tar")
            .arg("-C")
            .arg(root)
            .arg("-xpf")
            .arg(archive),
    )
}

fn restore(archive: &Path) -> Result<(), String> {
    let systemctl = |words: &[&str]| run_command(Command::new("systemctl").args(words));
    let all = |word: &'static str| [&[word][..], &SERVICES[..]].concat();
    // Not running is no reason to stop here.
    let _ = systemctl(&all("stop"));
    put_back(Path::new("/"), archive)?;
    let _ = run_command(Command::new("udevadm").args(["control", "--reload-rules"]));
    systemctl(&["daemon-reload"])?;
    let _ = systemctl(&["restart", "bluealsa.service"]);
    systemctl(&all("start"))
}

/// Waits until every service has run for a while, and the core takes
/// connections. What it says there is not looked at: a newer one may say it in
/// a way that this older program does not know.
fn started(socket: &str) -> Result<(), String> {
    let until = Instant::now() + START;
    let mut steady: Option<(String, Instant)> = None;
    while Instant::now() < until {
        thread::sleep(Duration::from_secs(1));
        steady = match (steady, running()) {
            (Some((before, since)), Some(now)) if before == now => {
                if since.elapsed() >= STEADY && UnixStream::connect(socket).is_ok() {
                    return Ok(());
                }
                Some((before, since))
            }
            (_, now) => now.map(|now| (now, Instant::now())),
        };
    }
    Err("does not keep running".into())
}

/// The services' processes, while all of them run: another one after a
/// restart.
fn running() -> Option<String> {
    let output = Command::new("systemctl")
        .args(["show", "--property=ActiveState,MainPID"])
        .args(SERVICES)
        .output()
        .ok()?;
    let states = String::from_utf8_lossy(&output.stdout).into_owned();
    (states.matches("ActiveState=active\n").count() == SERVICES.len()).then_some(states)
}

/// Starts the update, which goes on without the helper that asked: the
/// installer restarts that one too.
pub fn start() -> Result<(), String> {
    let start = || -> zbus::Result<()> {
        let connection = zbus::blocking::Connection::system()?;
        connection.call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "StartUnit",
            &(SERVICE, "fail"),
        )?;
        Ok(())
    };
    start().map_err(|e| {
        warn!(%e, "could not start {SERVICE}");
        "The update could not be started. Install NavBridge again with its installer.".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn what_was_installed_comes_back_whole() {
        let folder = std::env::temp_dir().join(format!("navbridge-back-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let root = folder.join("root");
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        let core = "opt/navbridge/bin/navbridge-core";
        write(core, "old");
        fs::set_permissions(root.join(core), fs::Permissions::from_mode(0o755)).unwrap();
        write("etc/systemd/system/navbridge-core.service", "old");
        write("etc/systemd/system/ssh.service", "the system's");
        write("etc/udev/rules.d/71-navbridge-ibus.rules", "old");
        write(SETTINGS, "old");
        write("var/lib/other/settings.toml", "another's");
        assert_eq!(
            installed_files(&root),
            [
                "etc/systemd/system/navbridge-core.service",
                "etc/udev/rules.d/71-navbridge-ibus.rules",
                "opt/navbridge",
                SETTINGS,
            ]
            .map(PathBuf::from)
        );
        let archive = folder.join("previous.tar");
        keep(&root, &archive).unwrap();

        for path in [core, "etc/systemd/system/navbridge-core.service", SETTINGS] {
            write(path, "new");
        }
        write("etc/systemd/system/ssh.service", "changed since");
        fs::set_permissions(root.join("etc"), fs::Permissions::from_mode(0o711)).unwrap();
        put_back(&root, &archive).unwrap();
        for path in [core, "etc/systemd/system/navbridge-core.service", SETTINGS] {
            assert_eq!(read(path), "old", "{path}");
        }
        let mode = |path: &str| fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(core), 0o755);
        // Nothing else is touched, the folders around included.
        assert_eq!(read("etc/systemd/system/ssh.service"), "changed since");
        assert_eq!(mode("etc"), 0o711);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_command_says_its_last_line() {
        let failed =
            run_command(Command::new("sh").args(["-c", "echo one >&2; echo two >&2; false"]));
        assert_eq!(failed, Err("two".into()));
        assert_eq!(
            run_command(&mut Command::new("false")),
            Err("false failed".into())
        );
    }
}
