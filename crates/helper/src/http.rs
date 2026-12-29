//! The little of HTTP/1.1 that one page needs: a request, its answer, and the
//! connection closes. Every wait ends, since a phone can leave at any moment,
//! and the address is let go at once, since the phone may give it again.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::debug;

/// A request takes no longer than this to come, nor its answer to go.
const TIME: Duration = Duration::from_secs(10);
/// A long body may take its time, but not stop for longer than this.
const STALLED: Duration = Duration::from_secs(30);
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 4096;
/// Of a body that is read as it comes, a NavBridge archive.
const MAX_LONG: u64 = 100 * 1024 * 1024;
/// Of a long body, no more than about this is on its way at once. The phone
/// would otherwise queue seconds of it for Bluetooth, and the page's other
/// requests, how far it is and to cancel it, would wait behind.
const ON_ITS_WAY: libc::c_int = 32 * 1024;
/// Read of a request already refused.
const MAX_REFUSED: u64 = 64 * 1024;
/// A browser opens a few at once; others wait in the system's queue.
const MAX_CONNECTIONS: usize = 8;
const CLOSE_CHECK_MS: i32 = 200;

pub struct Request<'a> {
    pub peer: SocketAddr,
    pub method: String,
    /// Without what follows a `?`.
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// A body too long for `body`, for its handler to read or to refuse.
    pub coming: Option<Coming<'a>>,
}

/// A long body, still on its way.
pub struct Coming<'a> {
    stream: &'a mut TcpStream,
    /// What came along with the head.
    begun: io::Cursor<Vec<u8>>,
    pub length: u64,
    left: u64,
}

impl Read for Coming<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let most = usize::try_from(self.left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let buffer = &mut buffer[..most];
        if buffer.is_empty() {
            return Ok(0);
        }
        let count = match self.begun.read(buffer)? {
            0 => self.stream.read(buffer)?,
            count => count,
        };
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        Ok(count)
    }
}

impl Request<'_> {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct Answer {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    fn send(&self, stream: &mut TcpStream) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            204 => "No Content",
            _ => "Refused",
        };
        let mut message = format!("HTTP/1.1 {} {reason}\r\n", self.status);
        for (name, value) in &self.headers {
            message += &format!("{name}: {value}\r\n");
        }
        message += "Cache-Control: no-store\r\nConnection: close\r\n";
        if self.status != 204 {
            message += &format!("Content-Length: {}\r\n", self.body.len());
        }
        message += "\r\n";
        let mut message = message.into_bytes();
        message.extend_from_slice(&self.body);
        stream.write_all(&message)
    }
}

/// Answers requests at one address until it is dropped.
pub struct Server {
    pub address: SocketAddr,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn open(
        address: SocketAddrV4,
        answer: impl Fn(&mut Request) -> Answer + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let closing = Arc::new(AtomicBool::new(false));
        let stop = closing.clone();
        let answer = Arc::new(answer);
        let open = Arc::new(AtomicUsize::new(0));
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut waiting = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if open.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                // SAFETY: one valid pollfd for the call, on a descriptor the
                // listener keeps open.
                if unsafe { libc::poll(&mut waiting, 1, CLOSE_CHECK_MS) } <= 0 {
                    continue;
                }
                let (stream, peer) = match listener.accept() {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        debug!(%e, "a connection to the settings page");
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                };
                open.fetch_add(1, Ordering::Relaxed);
                let (answer, open) = (answer.clone(), open.clone());
                thread::spawn(move || {
                    if let Err(e) = serve(stream, peer, &*answer) {
                        debug!(%e, "a request to the settings page");
                    }
                    open.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
        Ok(Self {
            address,
            closing,
            thread: Some(thread),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        // It lets go of the address; a request under way ends by itself.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    mut stream: TcpStream,
    peer: SocketAddr,
    answer: &impl Fn(&mut Request) -> Answer,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(TIME))?;
    let (answer, whole) = match read_request(&mut stream, peer)? {
        Ok(mut request) => {
            let answer = answer(&mut request);
            (answer, request.coming.is_none_or(|body| body.left == 0))
        }
        Err(status) => (Answer::status(status), false),
    };
    answer.send(&mut stream)?;
    if !whole {
        // Closed with some of the request unread, the connection would be cut
        // before the answer is.
        stream.shutdown(Shutdown::Write)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        io::copy(&mut stream.take(MAX_REFUSED), &mut io::sink())?;
    }
    Ok(())
}

/// The request, or the status that refuses it.
fn read_request(stream: &mut TcpStream, peer: SocketAddr) -> io::Result<Result<Request<'_>, u16>> {
    let until = Instant::now() + TIME;
    let mut received = Vec::new();
    let head = loop {
        if let Some(end) = received.windows(4).position(|at| at == b"\r\n\r\n") {
            break end;
        }
        if received.len() > MAX_HEAD {
            return Ok(Err(431));
        }
        read_some(stream, &mut received, until)?;
    };
    let mut body = received.split_off(head + 4);
    let Some(mut request) = parse_head(&received[..head], peer) else {
        return Ok(Err(400));
    };
    if request.header("Transfer-Encoding").is_some() {
        return Ok(Err(411));
    }
    let length = match request.header("Content-Length").map(str::parse::<u64>) {
        None => 0,
        Some(Ok(length)) if length <= MAX_LONG => length,
        Some(Ok(_)) => return Ok(Err(413)),
        Some(Err(_)) => return Ok(Err(400)),
    };
    if length > MAX_BODY as u64 {
        stream.set_read_timeout(Some(STALLED))?;
        keep_short(stream)?;
        request.coming = Some(Coming {
            stream,
            begun: io::Cursor::new(body),
            length,
            left: length,
        });
        return Ok(Ok(request));
    }
    let length = length as usize;
    while body.len() < length {
        read_some(stream, &mut body, until)?;
    }
    body.truncate(length);
    request.body = body;
    Ok(Ok(request))
}

fn read_some(stream: &mut TcpStream, received: &mut Vec<u8>, until: Instant) -> io::Result<()> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    stream.set_read_timeout(Some(left))?;
    let mut buffer = [0; 2048];
    match stream.read(&mut buffer)? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        count => {
            received.extend_from_slice(&buffer[..count]);
            Ok(())
        }
    }
}

/// Has the other side send only what fits a small buffer here.
fn keep_short(stream: &TcpStream) -> io::Result<()> {
    let size = ON_ITS_WAY;
    // SAFETY: the option's value is an int, which outlives the call.
    let set = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const size).cast(),
            size_of_val(&size) as libc::socklen_t,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn parse_head(head: &[u8], peer: SocketAddr) -> Option<Request<'static>> {
    let mut lines = std::str::from_utf8(head).ok()?.split("\r\n");
    let mut request = lines.next()?.split(' ');
    let (method, target, version) = (request.next()?, request.next()?, request.next()?);
    if request.next().is_some() || !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return None;
    }
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect::<Option<_>>()?;
    Some(Request {
        peer,
        method: method.into(),
        path: target.split('?').next()?.into(),
        headers,
        body: Vec::new(),
        coming: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that answers with what it got, a long body only at /long, and
    /// what comes back for these bytes, sent in two parts.
    fn answer_to(message: &str) -> String {
        let server = Server::open("127.0.0.1:0".parse().unwrap(), |request| {
            if let Some(coming) = &mut request.coming {
                let mut body = Vec::new();
                if request.path != "/long" {
                    return Answer::status(413);
                }
                if coming.read_to_end(&mut body).is_err() {
                    return Answer::status(400);
                }
                assert_eq!(body.len() as u64, coming.length);
                request.body = body;
            }
            let mut answer = Answer::status(200).with("X-Method", &request.method);
            answer.body = [request.path.as_bytes(), b" ", &request.body].concat();
            answer
        })
        .unwrap();
        let mut stream = TcpStream::connect(server.address).unwrap();
        let (first, second) = message.split_at(message.len() / 2);
        stream.write_all(first.as_bytes()).unwrap();
        thread::sleep(Duration::from_millis(20));
        let _ = stream.write_all(second.as_bytes());
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn a_request_in_pieces_is_put_together() {
        let answer = answer_to("POST /api/set?x=1 HTTP/1.1\r\ncontent-length: 5\r\n\r\nhello");
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\nX-Method: POST\r\n"));
        assert!(answer.contains("\r\nConnection: close\r\n"));
        assert!(answer.ends_with("\r\nContent-Length: 14\r\n\r\n/api/set hello"));
    }

    #[test]
    fn a_long_body_is_read_by_its_handler_as_it_comes() {
        let body = "0123456789".repeat(100_000);
        let head = |path: &str, length: usize| {
            format!("POST {path} HTTP/1.1\r\nContent-Length: {length}\r\n\r\n")
        };
        let answer = answer_to(&(head("/long", body.len()) + &body));
        assert!(answer.starts_with("HTTP/1.1 200 "));
        assert!(answer.ends_with(&format!("\r\n\r\n/long {body}")));
        // Refused before all of it came, the answer still arrives.
        let short = "x".repeat(5000);
        let answer = answer_to(&(head("/other", 5000) + &short));
        assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
        assert!(answer_to(&head("/long", 100 * 1024 * 1024 + 1)).starts_with("HTTP/1.1 413 "));
    }

    #[test]
    fn a_long_body_cut_short_is_no_body() {
        let server = Server::open("127.0.0.1:0".parse().unwrap(), |request| {
            let coming = request.coming.as_mut().unwrap();
            let ended = io::copy(coming, &mut io::sink()).unwrap_err();
            assert_eq!(ended.kind(), io::ErrorKind::UnexpectedEof);
            Answer::status(400)
        })
        .unwrap();
        let mut stream = TcpStream::connect(server.address).unwrap();
        stream
            .write_all(b"POST / HTTP/1.1\r\nContent-Length: 9999\r\n\r\nbegun")
            .unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 400 "), "{answer}");
    }

    #[test]
    fn what_is_no_request_is_refused() {
        for (message, status) in [
            ("hello\r\n\r\n", 400),
            ("GET http://elsewhere/ HTTP/1.1\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nno colon\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 4097\r\n\r\n", 413),
            ("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", 411),
        ] {
            let answer = answer_to(message);
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status} ")),
                "{answer}"
            );
        }
    }

    #[test]
    fn a_phone_that_left_mid_request_does_not_keep_the_address() {
        let answer = |_: &mut Request| Answer::status(204);
        let server = Server::open("127.0.0.1:0".parse().unwrap(), answer).unwrap();
        let SocketAddr::V4(address) = server.address else {
            unreachable!()
        };
        let mut left = TcpStream::connect(address).unwrap();
        left.write_all(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\n")
            .unwrap();
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        drop(server);
        assert!(started.elapsed() < Duration::from_secs(2));
        // The same address, as the phone gives it again.
        let again = Server::open(address, answer).unwrap();
        let mut stream = TcpStream::connect(again.address).unwrap();
        stream.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 204 "));
        drop(left);
    }
}
