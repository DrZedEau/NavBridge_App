//! The microcontroller's USB serial port, which NavBridge reads, and which
//! takes the board's commands.
//!
//! Opening it starts a session with the board, and closing it ends one.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    time::Duration,
};

pub struct Port(File);

impl Port {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(path)?;
        let fd = file.as_raw_fd();
        // SAFETY: terminal settings of the descriptor `file` owns.
        unsafe {
            let mut settings: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut settings) < 0 {
                return Err(io::Error::last_os_error());
            }
            // Bytes as they come, and nothing echoed back to the board.
            libc::cfmakeraw(&mut settings);
            // A port closed at 1200 baud restarts some boards, such as the
            // previous one's ATmega32U4, into their bootloader; USB ignores
            // the rate otherwise.
            libc::cfsetispeed(&mut settings, libc::B115200);
            libc::cfsetospeed(&mut settings, libc::B115200);
            if libc::tcsetattr(fd, libc::TCSANOW, &settings) < 0 {
                return Err(io::Error::last_os_error());
            }
            // Nobody else, such as GPSD looking for receivers, opens it meanwhile.
            libc::ioctl(fd, libc::TIOCEXCL);
        }
        Ok(Self(file))
    }

    /// Sends the board one of its commands, such as "RGB RPI", as a line.
    pub fn send(&mut self, command: &str) -> io::Result<()> {
        self.0.write_all(format!("{command}\n").as_bytes())
    }

    /// Waits up to `limit` for bytes, or until `wake` is readable, and
    /// returns how many arrived, perhaps none. Unplugging the board is an
    /// error.
    pub fn read(
        &mut self,
        buffer: &mut [u8],
        limit: Duration,
        wake: BorrowedFd,
    ) -> io::Result<usize> {
        let mut fds = [self.0.as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: two pollfds, for open descriptors.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, limit.as_millis() as libc::c_int) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted {
                Ok(0)
            } else {
                Err(e)
            };
        }
        let fd = fds[0];
        if fd.revents == 0 {
            return Ok(0);
        }
        if fd.revents & libc::POLLIN == 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the interface went away",
            ));
        }
        match self.0.read(buffer)? {
            0 => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the interface went away",
            )),
            n => Ok(n),
        }
    }
}
