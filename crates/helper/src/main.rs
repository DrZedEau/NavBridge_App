//! Serves NavBridge's settings page to a phone over Bluetooth. While a paired
//! phone shares its connection (Android's Bluetooth tethering), the helper
//! joins it, and any browser on the phone opens the page at the Pi's address
//! there. The car's screen shows the address, as a QR code too, until one has.
//! The page is at that address alone: neither the hotspot nor the home Wi-Fi
//! has it, and the phone, paired with the car, is trusted without a code.
//!
//! The helper changes no setting itself: the core lists them, applies each
//! choice and saves it, as from the CD changer menu. The page also updates
//! NavBridge and its board's firmware, and phones' sessions are held off
//! meanwhile. With `--install-update` the same program, then run as root, is
//! what installs NavBridge's update: from GitHub, or an archive that the page
//! sent.

mod backend;
mod board;
mod http;
mod install;
mod link;
mod package;
mod progress;
mod releases;
mod updates;
mod web;

use std::env;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::backend::Core;
use crate::link::Link;
use crate::package::Sent;
use crate::releases::{Releases, VERSION};
use crate::updates::Updates;
use crate::web::Site;
use navbridge_common::{ClientCommand, WebPage, DEFAULT_SOCKET_PATH, WEB_PAGE_TIME};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const HELP: &str = "\
NavBridge Helper

Usage: navbridge-helper [--socket PATH] [--port N | --listen IP:PORT]

Serves the settings page to a phone that shares its connection over Bluetooth.
  --port            its port there (default 80)
  --version         says NavBridge's version
  --install-update  as root: installs NavBridge's newest release, or the
                    archive that the page sent, and ends;
                    navbridge-update.service does this for the page

For development:
  --listen          serve the page at this address instead, without Bluetooth
  --releases        look for releases at this address, which answers as GitHub's
                    https://api.github.com/repos/OWNER/PROJECT
  --firmware        the board's firmware, instead of the one that comes with it";

/// How often the link is looked at, and how soon a page opened shows.
const TICK: Duration = Duration::from_millis(500);
/// After a failed start, such as a port in use.
const RETRY: Duration = Duration::from_secs(10);

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();
    if let Err(err) = run() {
        eprintln!("navbridge-helper: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    let releases = Releases::new(args.releases);
    if args.install {
        return install::run(&releases, args.socket).map_err(Into::into);
    }
    info!(version = VERSION, "NavBridge helper started");
    let (core, events) = Core::connect(args.socket);
    let core = Arc::new(core);
    let updates = Updates::new(core.clone(), releases, &args.firmware, Sent::new());
    updates.follow();
    if args.listen.is_none() {
        link::keep_joining(core.clone(), updates.internet());
    }
    let mut site: Option<Site> = None;
    let mut shown: Option<WebPage> = None;
    let mut notice: Option<String> = None;
    let mut starts = 0;
    let mut told = Instant::now();
    let mut retry = Instant::now();
    loop {
        core.follow(&events, TICK);
        let link = args.listen.map(Link::fixed).or_else(link::current);
        if site.as_ref().map(|site| &site.link) != link.as_ref() {
            if site.take().is_some() {
                info!("the settings page is closed: the phone's connection is gone");
                updates.left();
            }
            if let Some(link) = link.filter(|_| Instant::now() >= retry) {
                match Site::open(link, args.port, core.clone(), updates.clone()) {
                    Ok(open) => {
                        info!(address = open.address, "the settings page is open");
                        site = Some(open);
                    }
                    Err(e) => {
                        warn!(%e, "could not open the settings page");
                        retry = Instant::now() + RETRY;
                    }
                }
            }
        }
        // The car's screen shows it, and the core holds phones off for
        // maintenance: told at each change, as the core starts, and again before it
        // would drop them.
        let page = site.as_ref().map(|site| WebPage {
            address: site.address.clone(),
            opened: site.opened(),
        });
        let now = updates.notice();
        let anew = std::mem::replace(&mut starts, core.starts()) != core.starts();
        let again = anew || told.elapsed() >= WEB_PAGE_TIME / 3;
        if again {
            told = Instant::now();
        }
        if page != shown || (again && page.is_some()) {
            core.send(ClientCommand::ShowWebPage { page: page.clone() });
            shown = page;
        }
        if now != notice || (again && now.is_some()) {
            core.send(ClientCommand::HoldPhones {
                notice: now.clone(),
            });
            notice = now;
        }
    }
}

struct Args {
    socket: String,
    port: u16,
    /// For development, without Bluetooth: the page at this address.
    listen: Option<SocketAddrV4>,
    /// For development: where to look for releases instead of GitHub.
    releases: Option<String>,
    /// The board's firmware that comes with NavBridge.
    firmware: PathBuf,
    /// Install NavBridge's update, and end.
    install: bool,
}

/// Beside the folder this program is in, in a release and once installed.
fn bundled_firmware() -> PathBuf {
    let program = env::current_exe().unwrap_or_default();
    let release = program.ancestors().nth(2).unwrap_or(Path::new("/"));
    release.join("firmware/navbridge-cm4-mcu.bin")
}

fn parse_args() -> Result<Args, Box<dyn std::error::Error>> {
    let mut parsed = Args {
        socket: DEFAULT_SOCKET_PATH.into(),
        port: 80,
        listen: None,
        releases: None,
        firmware: bundled_firmware(),
        install: false,
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                let path = PathBuf::from(args.next().ok_or("--socket needs a path")?);
                parsed.socket = path.to_string_lossy().into_owned();
            }
            "--port" => parsed.port = args.next().ok_or("--port needs a number")?.parse()?,
            "--listen" => {
                let address: SocketAddrV4 =
                    args.next().ok_or("--listen needs an address")?.parse()?;
                parsed.port = address.port();
                parsed.listen = Some(address);
            }
            "--releases" => {
                parsed.releases = Some(args.next().ok_or("--releases needs an address")?);
            }
            "--firmware" => {
                parsed.firmware = PathBuf::from(args.next().ok_or("--firmware needs a path")?);
            }
            "--install-update" => parsed.install = true,
            "--version" => {
                println!("{VERSION}");
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    Ok(parsed)
}
