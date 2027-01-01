//! Shows the NavBridge splash on the panel while the Pi boots: from when the
//! display driver starts until the UI takes the display. Started by udev as
//! soon as `/dev/fb0` appears (scripts/install_systemd.sh installs it).

mod framebuffer;
mod picture;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use framebuffer::{release_console, Framebuffer};
use navbridge_common::Theme;
use picture::Picture;

const USAGE: &str = "\
Usage: navbridge-splash [--framebuffer PATH] [--settings PATH] [--keep-console] IMAGE.png
       navbridge-splash --check IMAGE.png

Shows IMAGE.png on the framebuffer (default /dev/fb0), cropped and scaled to
fill the panel, and stops the text console drawing over it.
--settings      settings.toml, whose theme chooses IMAGE-blue.png or
                IMAGE-red.png beside IMAGE.png, where there is one.
--keep-console  leave the text console as it is.
--check         only read the image and print its size.";

struct Options {
    framebuffer: PathBuf,
    settings: Option<PathBuf>,
    keep_console: bool,
    check: bool,
    image: PathBuf,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut framebuffer = PathBuf::from("/dev/fb0");
    let (mut settings, mut image) = (None, None);
    let (mut keep_console, mut check) = (false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--framebuffer" => {
                framebuffer = args.next().ok_or("--framebuffer needs a path")?.into();
            }
            "--settings" => {
                settings = Some(args.next().ok_or("--settings needs a path")?.into());
            }
            "--keep-console" => keep_console = true,
            "--check" => check = true,
            "--help" | "-h" => return Err(String::new()),
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
            _ if image.is_none() => image = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    Ok(Options {
        framebuffer,
        settings,
        keep_console,
        check,
        image: image.ok_or("no image given")?,
    })
}

/// The theme's own image, such as splash-blue.png beside splash.png. The
/// default theme's is `image` itself, and so is a theme's that has none: an
/// image of the owner's shows with every theme.
fn themed(image: &Path, theme: Theme) -> PathBuf {
    let stem = image.file_stem().unwrap_or_default().to_string_lossy();
    let own = image.with_file_name(format!("{stem}-{}.png", theme.name().to_lowercase()));
    if theme != Theme::default() && own.is_file() {
        own
    } else {
        image.into()
    }
}

fn run(options: &Options) -> Result<(), String> {
    let image = match &options.settings {
        Some(settings) => themed(&options.image, Theme::saved(settings)),
        None => options.image.clone(),
    };
    let bytes = std::fs::read(&image).map_err(|e| format!("read {}: {e}", image.display()))?;
    let picture = Picture::decode(&bytes)?;
    if options.check {
        println!("{}: {}x{}", image.display(), picture.width, picture.height);
        return Ok(());
    }
    if !options.keep_console {
        // The splash still shows if this fails; the console may then draw on it.
        if let Err(e) = release_console(Path::new("/sys/class/vtconsole")) {
            eprintln!("navbridge-splash: release the text console: {e}");
        }
    }
    let framebuffer = Framebuffer::open(&options.framebuffer)?;
    framebuffer.show(&picture)?;
    let layout = &framebuffer.layout;
    println!(
        "{} shown at {}x{}, {} bits per pixel",
        image.display(),
        layout.width,
        layout.height,
        layout.bytes_per_pixel * 8
    );
    Ok(())
}

fn main() -> ExitCode {
    let options = match options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("navbridge-splash: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("navbridge-splash: {e}");
            ExitCode::FAILURE
        }
    }
}
