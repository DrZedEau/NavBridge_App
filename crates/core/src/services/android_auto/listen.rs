//! Phones over TCP: those that join the hotspot, and the phone's head unit
//! server for development.

use std::net::{SocketAddr, TcpListener};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{io, thread};

use super::{tcp, transport::Transport};
use tracing::{debug, info, warn};

/// How often the head unit server is tried while it is not answering.
pub(super) const SERVER_RETRY: Duration = Duration::from_secs(5);

/// How often listening on the hotspot's address is tried again after failing,
/// such as while another program holds the port.
pub(super) const LISTEN_RETRY: Duration = Duration::from_secs(2);

/// Development: the head unit server that Android Auto's developer settings
/// start on the phone, tried while no phone is plugged in by USB.
pub(super) struct HeadUnitServer {
    pub(super) address: Option<SocketAddr>,
    pub(super) next_try: Instant,
}

/// The core switches the listener even while the session thread is busy
/// with USB. A phone belongs to the particular listener that accepted it.
pub(super) struct WirelessListener {
    address: SocketAddr,
    state: Mutex<Binding>,
}

struct Binding {
    enabled: bool,
    listener: Option<Arc<TcpListener>>,
    next_try: Instant,
}

/// A non-blocking listener on `address`, even while no interface has that
/// address (IP_FREEBIND), as the hotspot's while the hotspot starts.
pub(super) fn listen_before_address(address: SocketAddr) -> io::Result<TcpListener> {
    let SocketAddr::V4(address) = address else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an IPv4 address is needed",
        ));
    };
    let raw = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: address.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from(*address.ip()).to_be(),
        },
        sin_zero: [0; 8],
    };
    let on: libc::c_int = 1;
    let on_length = std::mem::size_of_val(&on) as libc::socklen_t;
    // SAFETY: a socket owned here, given an option and an address of the
    // lengths passed.
    unsafe {
        let fd = libc::socket(
            libc::AF_INET,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = OwnedFd::from_raw_fd(fd);
        let option = (&raw const on).cast();
        let pointer = (&raw const raw).cast::<libc::sockaddr>();
        let length = std::mem::size_of_val(&raw) as libc::socklen_t;
        if libc::setsockopt(fd, libc::IPPROTO_IP, libc::IP_FREEBIND, option, on_length) < 0
            || libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, option, on_length) < 0
            || libc::bind(fd, pointer, length) < 0
            || libc::listen(fd, 8) < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(TcpListener::from(socket))
    }
}

impl HeadUnitServer {
    pub(super) fn connect(&mut self, wake: &SyncSender<()>) -> Option<tcp::Transport> {
        let address = self.address?;
        let now = Instant::now();
        if now < self.next_try {
            return None;
        }
        // Also spaces out sessions that the server ends at once, such as an
        // `adb forward` whose phone has stopped its server.
        self.next_try = now + SERVER_RETRY;
        tcp::Transport::connect(address, wake)
            .inspect_err(|e| debug!(%e, %address, "head unit server not answering"))
            .ok()
    }
}

impl WirelessListener {
    pub(super) fn new(address: SocketAddr, enabled: bool) -> Self {
        let hotspot = Self {
            address,
            state: Mutex::new(Binding {
                enabled: false,
                listener: None,
                next_try: Instant::now(),
            }),
        };
        hotspot.set_enabled(enabled);
        hotspot
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let mut state = self.state.lock().unwrap();
        if state.enabled == enabled {
            return;
        }
        state.enabled = enabled;
        if enabled {
            state.next_try = Instant::now();
            self.bind(&mut state);
        } else if let Some(listener) = state.listener.take() {
            // On Linux shutdown wakes poll and stops listening immediately,
            // even if wait() still holds a reference to the socket.
            // SAFETY: listener owns this open TCP socket throughout the call.
            unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
            info!(address = %self.address, "stopped listening for wireless Android Auto phones");
        }
    }

    fn bind(&self, state: &mut Binding) {
        if state.enabled && state.listener.is_none() && Instant::now() >= state.next_try {
            state.next_try = Instant::now() + LISTEN_RETRY;
            match listen_before_address(self.address) {
                Ok(listener) => {
                    info!(address = %self.address, "waiting for wireless Android Auto phones");
                    state.listener = Some(Arc::new(listener));
                }
                Err(e) => warn!(%e, address = %self.address, "cannot wait for wireless phones"),
            }
        }
    }

    pub(super) fn accept(&self, wake: &SyncSender<()>) -> Option<Transport> {
        let mut state = self.state.lock().unwrap();
        self.bind(&mut state);
        let listener = state.listener.as_ref()?;
        let (stream, _) = listener.accept().ok()?;
        let source = Arc::downgrade(listener);
        drop(state);
        tcp::Transport::accepted(stream, wake)
            .map(|tcp| Transport::Wifi(tcp, source))
            .inspect_err(|e| warn!(%e, "wireless phone connection failed"))
            .ok()
    }

    #[cfg(test)]
    pub(super) fn listening_address(&self) -> Option<SocketAddr> {
        self.state
            .lock()
            .unwrap()
            .listener
            .as_ref()?
            .local_addr()
            .ok()
    }

    /// Sleeps for `pause`, or until a phone connects or wireless mode changes.
    pub(super) fn wait(&self, pause: Duration) {
        let listener = self.state.lock().unwrap().listener.clone();
        let Some(listener) = listener else {
            thread::park_timeout(pause);
            return;
        };
        let mut fd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, for the listener's open descriptor.
        unsafe { libc::poll(&mut fd, 1, pause.as_millis() as libc::c_int) };
    }
}

#[test]
fn wireless_off_wakes_idle_discovery_and_releases_the_port() {
    let hotspot = WirelessListener::new("127.0.0.1:0".parse().unwrap(), true);
    let address = hotspot.listening_address().unwrap();
    thread::scope(|scope| {
        let waiter = scope.spawn(|| hotspot.wait(Duration::from_secs(5)));
        let started = Instant::now();
        loop {
            let state = hotspot.state.lock().unwrap();
            if Arc::strong_count(state.listener.as_ref().unwrap()) > 1 {
                break;
            }
            drop(state);
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(1));
        }
        hotspot.set_enabled(false);
        let _replacement = listen_before_address(address).unwrap();
        waiter.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
    });
}
