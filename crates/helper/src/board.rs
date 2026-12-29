//! New firmware for the board's microcontroller. The core has it start its
//! bootloader, a USB device of its own, and dfu-util writes the firmware there.
//! The bootloader starts it once it is whole; until then the board waits in the
//! bootloader, through a loss of power too, so an update cut short is only
//! started again.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::Core;
use navbridge_common::ClientCommand;
use tracing::{debug, info, warn};

/// The NavBridge bootloader on USB.
const VENDOR: &str = "0483";
const PRODUCT: &str = "5741";
const USB_DEVICES: &str = "/sys/bus/usb/devices";
/// What the firmware says to VERSION, which its image has as it is.
const VERSION_REPLY: &[u8] = b"VERSION NavBridge-CM4 ";
const BOOTLOADER: Duration = Duration::from_secs(10);
/// The new firmware's start, and the core's next session with it.
const BACK: Duration = Duration::from_secs(20);
const TRIES: u32 = 3;

/// The firmware that comes with this NavBridge.
pub struct Firmware {
    pub version: String,
    image: PathBuf,
}

impl Firmware {
    pub fn at(image: &Path) -> Option<Self> {
        let version = version_in(&fs::read(image).ok()?)?;
        Some(Self {
            version,
            image: image.into(),
        })
    }
}

fn version_in(image: &[u8]) -> Option<String> {
    let at = image
        .windows(VERSION_REPLY.len())
        .position(|bytes| bytes == VERSION_REPLY)?;
    let version: String = image[at + VERSION_REPLY.len()..]
        .iter()
        .take_while(|byte| byte.is_ascii_graphic())
        .map(|&byte| char::from(byte))
        .collect();
    (!version.is_empty()).then_some(version)
}

/// Whether the board waits in its bootloader.
pub fn in_bootloader() -> bool {
    has_bootloader(Path::new(USB_DEVICES))
}

fn has_bootloader(devices: &Path) -> bool {
    let is = |device: &Path, name: &str, value: &str| {
        fs::read_to_string(device.join(name)).is_ok_and(|text| text.trim() == value)
    };
    fs::read_dir(devices)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let device = entry.path();
            is(&device, "idVendor", VENDOR) && is(&device, "idProduct", PRODUCT)
        })
}

/// Writes the firmware, and waits until the board runs it.
pub fn update(core: &Core, firmware: &Firmware) -> Result<(), String> {
    if !in_bootloader() {
        core.send(ClientCommand::StartBootloader);
        if !within(BOOTLOADER, in_bootloader) {
            return Err("The board did not get ready for it, and keeps its firmware.".into());
        }
    }
    for attempt in 1..=TRIES {
        info!(
            version = firmware.version,
            attempt, "writing the board's firmware"
        );
        // udev gives the account its access a moment after the board appears.
        thread::sleep(Duration::from_millis(700));
        let written = write(&firmware.image);
        // The board leaves as soon as it has everything, which dfu-util can
        // take for an error: what the board then says decides.
        let runs = || core.board_firmware().as_deref() == Some(&firmware.version);
        within(BACK, || runs() || (written.is_err() && in_bootloader()));
        if runs() {
            info!(
                version = firmware.version,
                "the board runs its new firmware"
            );
            return Ok(());
        }
        if let Err(e) = written {
            warn!(%e, "dfu-util");
        }
        if !in_bootloader() {
            return Err("The firmware is written, but the board has not come back. Turn the ignition off and on.".into());
        }
    }
    Err("The firmware could not be written. The board waits for it: try again.".into())
}

fn within(time: Duration, mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + time;
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    true
}

fn write(image: &Path) -> Result<(), String> {
    let device = format!("{VENDOR}:{PRODUCT}");
    let output = Command::new("timeout")
        .args(["60", "dfu-util", "--device", &device])
        .args(["--alt", "0", "--download"])
        .arg(image)
        .output()
        .map_err(|e| format!("{e}"))?;
    debug!(output = %String::from_utf8_lossy(&output.stdout), "dfu-util");
    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_firmware_says_its_version() {
        let image =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../firmware/navbridge-cm4-mcu.bin");
        let firmware = Firmware::at(&image).unwrap();
        assert!(
            firmware.version.len() >= 7 && !firmware.version.contains("dirty"),
            "{}",
            firmware.version
        );
        assert_eq!(version_in(b"no firmware"), None);
        assert_eq!(version_in(b"VERSION NavBridge-CM4 \0"), None);
        assert_eq!(
            version_in(b"\x01VERSION NavBridge-CM4 v1.2-3-gab\0more"),
            Some("v1.2-3-gab".into())
        );
    }

    #[test]
    fn the_bootloader_is_told_from_the_firmware_on_usb() {
        let folder = std::env::temp_dir().join(format!("navbridge-usb-{}", std::process::id()));
        let device = |name: &str, vendor: &str, product: &str| {
            let device = folder.join(name);
            fs::create_dir_all(&device).unwrap();
            fs::write(device.join("idVendor"), format!("{vendor}\n")).unwrap();
            fs::write(device.join("idProduct"), format!("{product}\n")).unwrap();
        };
        assert!(!has_bootloader(&folder));
        // An interface has neither.
        fs::create_dir_all(folder.join("1-1:1.0")).unwrap();
        device("1-1", "0483", "5740");
        assert!(!has_bootloader(&folder));
        device("1-1", "0483", "5741");
        assert!(has_bootloader(&folder));
        fs::remove_dir_all(folder).unwrap();
    }
}
