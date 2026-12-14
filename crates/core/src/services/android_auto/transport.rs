//! The link to the phone: USB accessory mode, or TCP. All carry the same
//! Android Auto bytes, and all wake the session thread after each read.
use super::{tcp, usb};
use std::{
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
        Weak,
    },
    thread,
    time::Duration,
};

pub enum Transport {
    Usb(usb::Transport),
    /// A weak reference lets wireless off retire this session even if
    /// wireless mode is back on before the session thread wakes.
    Wifi(tcp::Transport, Weak<TcpListener>),
    /// The phone's head unit server, for development.
    Tcp(tcp::Transport),
}

impl Transport {
    pub fn wireless_ended(&self) -> bool {
        matches!(self, Self::Wifi(_, listener) if listener.strong_count() == 0)
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Usb(_) => "USB",
            Self::Wifi(..) => "Wi-Fi",
            Self::Tcp(_) => "TCP",
        }
    }

    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        match self {
            Self::Usb(usb) => usb.write(data),
            Self::Wifi(tcp, _) | Self::Tcp(tcp) => tcp.write(data),
        }
    }

    /// The next read from the phone, if one has arrived. An error ends the
    /// session.
    pub fn try_read(&self) -> Option<Result<Vec<u8>, String>> {
        match self {
            Self::Usb(usb) => usb
                .try_read()
                .map(|read| read.map_err(|e| format!("Android USB disconnected: {e}"))),
            Self::Wifi(tcp, _) | Self::Tcp(tcp) => tcp.try_read().map(|read| {
                read.map_err(|e| format!("Android Auto {} connection ended: {e}", self.kind()))
            }),
        }
    }

    /// Makes the phone start over: USB re-enumerates, TCP closes.
    pub fn reset(&self) {
        match self {
            Self::Usb(usb) => usb.reset(),
            Self::Wifi(tcp, _) | Self::Tcp(tcp) => tcp.reset(),
        }
    }
}

/// Queues one read for the session thread and wakes it. While the queue is
/// full, the reader waits for the session to catch up. Returns false once the
/// session has gone or the transport is stopping.
pub fn deliver<T>(
    queue: &SyncSender<T>,
    wake: &SyncSender<()>,
    stopped: &AtomicBool,
    mut item: T,
) -> bool {
    loop {
        match queue.try_send(item) {
            Ok(()) => {
                let _ = wake.try_send(());
                return true;
            }
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => {
                if stopped.load(Ordering::Relaxed) {
                    return false;
                }
                item = back;
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
