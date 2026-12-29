//! The settings page: the page itself, the settings and updates as JSON, and
//! the archives it sends, at the Pi's address on the phone's network alone.
//!
//! The phone needs no code: it is paired with the car. What is kept out is any
//! other website open on it, which could otherwise have its browser send
//! commands here.

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::backend::Core;
use crate::http::{Answer, Request, Server};
use crate::link::Link;
use crate::updates::Updates;
use navbridge_common::{ClientCommand, MenuChoice, PhoneId};
use serde::Deserialize;
use tracing::info;

const PAGE: &str = include_str!("../web/index.html");

/// The page while it is open, at one address.
pub struct Site {
    pub link: Link,
    /// As the phone's browser takes it.
    pub address: String,
    opened: Arc<AtomicBool>,
    _server: Server,
}

impl Site {
    pub fn open(link: Link, port: u16, core: Arc<Core>, updates: Arc<Updates>) -> io::Result<Self> {
        let opened = Arc::new(AtomicBool::new(false));
        let handler = Handler {
            link,
            core,
            updates,
            opened: opened.clone(),
        };
        let server = Server::open(SocketAddrV4::new(link.address, port), move |request| {
            handler.answer(request)
        })?;
        let address = match server.address.port() {
            80 => format!("http://{}", link.address),
            port => format!("http://{}:{port}", link.address),
        };
        Ok(Self {
            link,
            address,
            opened,
            _server: server,
        })
    }

    /// A browser runs the page, or has since it is here.
    pub fn opened(&self) -> bool {
        self.opened.load(Ordering::Relaxed)
    }
}

#[derive(Deserialize)]
struct Set {
    key: String,
    value: String,
}

/// What the page does with phones: "pair", "stop_pairing", or with one of the
/// paired phones "prefer", "disconnect" and "forget"; "prefer" without a phone
/// calls them all.
#[derive(Deserialize)]
struct Phone {
    action: String,
    #[serde(default)]
    id: Option<PhoneId>,
}

impl Phone {
    fn choice(self) -> Option<MenuChoice> {
        Some(match (self.action.as_str(), self.id) {
            ("pair", None) => MenuChoice::Pairing(true),
            ("stop_pairing", None) => MenuChoice::Pairing(false),
            ("prefer", id) => MenuChoice::Prefer(id),
            ("disconnect", Some(id)) => MenuChoice::Disconnect(id),
            ("forget", Some(id)) => MenuChoice::Forget(id),
            _ => return None,
        })
    }
}

/// "check" for a new release, "maintenance" mode on or off, the update of the
/// "app" or the "board", or the archive sent: install the "file" or "drop_file".
#[derive(Deserialize)]
struct Update {
    what: String,
    #[serde(default)]
    on: bool,
}

struct Handler {
    link: Link,
    core: Arc<Core>,
    updates: Arc<Updates>,
    opened: Arc<AtomicBool>,
}

impl Handler {
    fn answer(&self, request: &mut Request) -> Answer {
        let inside = match request.peer.ip() {
            IpAddr::V4(peer) => self.link.has(peer),
            IpAddr::V6(_) => false,
        };
        if !inside {
            return Answer::status(403);
        }
        if !by_address(request.header("Host")) {
            return Answer::status(421);
        }
        if (request.method.as_str(), request.path.as_str()) == ("GET", "/") {
            return page();
        }
        // A browser sends this type for another site's page only after asking
        // here, which gets no permission; reading, that page would get nothing
        // anyway, but this one would seem to be open. The same goes for a file's.
        let file = (request.method.as_str(), request.path.as_str()) == ("POST", "/api/file");
        let content = if file {
            "application/octet-stream"
        } else {
            "application/json"
        };
        if request.header("Content-Type") != Some(content) {
            return Answer::status(415);
        }
        if request.coming.is_some() && !file {
            return Answer::status(413);
        }
        if !self.opened.swap(true, Ordering::Relaxed) {
            info!("a phone opened the settings page");
        }
        self.updates.seen();
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/state") => json(&self.core.state()),
            ("GET", "/api/updates") => json(&self.updates.view()),
            ("POST", "/api/set") => self.set(&request.body),
            ("POST", "/api/phone") => self.phone(&request.body),
            ("POST", "/api/update") => self.update(&request.body),
            ("POST", "/api/file") => self.file(request),
            _ => Answer::status(404),
        }
    }

    fn file(&self, request: &mut Request) -> Answer {
        let received = match &mut request.coming {
            Some(coming) => self.updates.receive(coming.length, coming),
            None => {
                let mut body: &[u8] = &request.body;
                let length = body.len() as u64;
                self.updates.receive(length, &mut body as &mut dyn Read)
            }
        };
        self.updated(received)
    }

    fn set(&self, body: &[u8]) -> Answer {
        let Ok(set) = serde_json::from_slice::<Set>(body) else {
            return Answer::status(400);
        };
        let answered = self.core.set(set.key, set.value);
        json(&self.core.known(answered))
    }

    fn phone(&self, body: &[u8]) -> Answer {
        let choice = serde_json::from_slice::<Phone>(body)
            .ok()
            .and_then(Phone::choice);
        let Some(choice) = choice else {
            return Answer::status(400);
        };
        self.core.send(ClientCommand::Choose { choice });
        json(&self.core.state())
    }

    fn update(&self, body: &[u8]) -> Answer {
        let Ok(update) = serde_json::from_slice::<Update>(body) else {
            return Answer::status(400);
        };
        let started = match update.what.as_str() {
            "check" => {
                self.updates.check();
                Ok(())
            }
            "maintenance" => self.updates.maintain(update.on),
            "app" => self.updates.update_app(),
            "board" => self.updates.update_board(),
            "file" => self.updates.install_file(),
            "drop_file" => self.updates.drop_file(),
            _ => return Answer::status(400),
        };
        self.updated(started)
    }

    /// The section as it is now, or why not.
    fn updated(&self, done: Result<(), String>) -> Answer {
        match done {
            Ok(()) => json(&self.updates.view()),
            Err(error) => {
                let mut answer = json(&serde_json::json!({ "error": error }));
                answer.status = 409;
                answer
            }
        }
    }
}

/// Whether the page was asked for by an address, as the QR code gives it. A
/// website that has its own name lead here would be asked for by that name.
fn by_address(host: Option<&str>) -> bool {
    let host = host.unwrap_or_default();
    let name = host.split_once(':').map_or(host, |(name, _)| name);
    name == "localhost" || name.parse::<Ipv4Addr>().is_ok()
}

fn json(value: &impl serde::Serialize) -> Answer {
    match serde_json::to_vec(value) {
        Ok(body) => {
            let mut answer = Answer::status(200).with("Content-Type", "application/json");
            answer.body = body;
            answer
        }
        Err(_) => Answer::status(500),
    }
}

/// The page, which loads nothing from anywhere else and shows in no other
/// site's frame.
fn page() -> Answer {
    let mut answer = Answer::status(200)
        .with("Content-Type", "text/html; charset=utf-8")
        .with(
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
             connect-src 'self'; img-src data:; frame-ancestors 'none'; base-uri 'none'; \
             form-action 'none'",
        )
        .with("X-Content-Type-Options", "nosniff")
        .with("Referrer-Policy", "no-referrer");
    answer.body = PAGE.into();
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tests::stand_in;
    use crate::package::tests::{good, Folder};
    use crate::updates::tests::{keeping, none};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn open() -> Site {
        open_with(none())
    }

    fn open_with(updates: Arc<Updates>) -> Site {
        let link = Link::fixed("127.0.0.1:0".parse().unwrap());
        Site::open(link, 0, stand_in(), updates).unwrap()
    }

    /// The status, and the whole answer.
    fn ask(site: &Site, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        let host = site.address.trim_start_matches("http://");
        ask_as(host, site, method, path, headers, body)
    }

    fn ask_as(
        host: &str,
        site: &Site,
        method: &str,
        path: &str,
        headers: &str,
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(site.address.trim_start_matches("http://")).unwrap();
        send(
            &mut stream,
            host,
            &format!("{method} {path}"),
            headers,
            body.as_bytes(),
        );
        answer_of(stream)
    }

    fn send(stream: &mut TcpStream, host: &str, what: &str, headers: &str, body: &[u8]) {
        write!(
            stream,
            "{what} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
    }

    fn answer_of(mut stream: TcpStream) -> (u16, String) {
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        (answer[9..12].parse().unwrap(), answer)
    }

    const JSON: &str = "Content-Type: application/json\r\n";

    #[test]
    fn the_page_opens_without_a_code_and_sets_settings() {
        let site = open();
        let (status, answer) = ask(&site, "GET", "/", "", "");
        assert_eq!(status, 200);
        assert!(answer.contains("<title>NavBridge</title>"));
        assert!(answer.contains("frame-ancestors 'none'"));
        assert!(!site.opened(), "fetched, as for a preview, it does not run");

        let (status, answer) = ask(&site, "GET", "/api/state", JSON, "");
        assert_eq!(status, 200);
        assert!(answer.contains(r#""value":"None""#) && answer.contains(r#""running":true"#));
        assert!(site.opened());
        let set = r#"{"key":"REVERSE","value":"PDC"}"#;
        let (status, answer) = ask(&site, "POST", "/api/set", JSON, set);
        assert_eq!(status, 200);
        assert!(answer.contains(r#""value":"PDC""#));
    }

    #[test]
    fn another_websites_requests_are_refused() {
        let site = open();
        let set = r#"{"key":"REVERSE","value":"PDC"}"#;
        // A form, or a script without permission, has only such types.
        for headers in ["", "Content-Type: text/plain\r\n"] {
            assert_eq!(ask(&site, "POST", "/api/set", headers, set).0, 415);
            assert_eq!(ask(&site, "GET", "/api/state", headers, "").0, 415);
        }
        // The browser's question for that permission.
        let (status, answer) = ask(&site, "OPTIONS", "/api/set", "", "");
        assert_eq!(status, 415);
        assert!(!answer.contains("Access-Control"));
        // A name of its own that leads here.
        let named = ask_as("evil.example", &site, "POST", "/api/set", JSON, set);
        assert_eq!(named.0, 421);
        assert_eq!(ask_as("evil.example:80", &site, "GET", "/", "", "").0, 421);
        assert!(!site.opened());
    }

    #[test]
    fn requests_the_page_does_not_make_are_refused() {
        let site = open();
        let set = r#"{"key":"REVERSE","value":"PDC"}"#;
        assert_eq!(ask(&site, "GET", "/api/set", JSON, "").0, 404);
        assert_eq!(ask(&site, "POST", "/api/other", JSON, set).0, 404);
        assert_eq!(ask(&site, "GET", "/../etc/passwd", JSON, "").0, 404);
        assert_eq!(ask(&site, "POST", "/api/set", JSON, "{").0, 400);
        let long = format!(r#"{{"key":"{}","value":""}}"#, "x".repeat(5000));
        assert_eq!(ask(&site, "POST", "/api/set", JSON, &long).0, 413);
        for body in [
            r#"{"action":"forget"}"#,
            r#"{"action":"pair","id":"/phone"}"#,
            r#"{"action":"reboot"}"#,
        ] {
            assert_eq!(ask(&site, "POST", "/api/phone", JSON, body).0, 400);
        }
        let prefer = r#"{"action":"prefer","id":"/phone"}"#;
        assert_eq!(ask(&site, "POST", "/api/phone", JSON, prefer).0, 200);
    }

    #[test]
    fn updates_say_what_there_is_and_why_not() {
        let site = open();
        let (status, answer) = ask(&site, "GET", "/api/updates", JSON, "");
        assert_eq!(status, 200);
        assert!(answer.contains(r#""board":{"installed":null"#), "{answer}");
        assert!(answer.contains(r#""maintenance":false"#));
        let board = r#"{"what":"board"}"#;
        let (status, answer) = ask(&site, "POST", "/api/update", JSON, board);
        assert_eq!(status, 409);
        assert!(answer.contains("Turn on maintenance mode"));
        let on = r#"{"what":"maintenance","on":true}"#;
        let (status, answer) = ask(&site, "POST", "/api/update", JSON, on);
        assert_eq!(status, 200);
        assert!(answer.contains(r#""maintenance":true"#));
        let (status, answer) = ask(&site, "POST", "/api/update", JSON, board);
        assert_eq!(status, 409);
        assert!(answer.contains("without firmware"));
        let check = r#"{"what":"check"}"#;
        assert_eq!(ask(&site, "POST", "/api/update", JSON, check).0, 200);
        // Nothing says what to install: that is not the page's to choose.
        let other = r#"{"what":"https://example.com/navbridge.tar.gz"}"#;
        assert_eq!(ask(&site, "POST", "/api/update", JSON, other).0, 400);
    }

    #[test]
    fn an_archive_is_sent_and_then_offered() {
        const FILE: &str = "Content-Type: application/octet-stream\r\n";
        let folder = Folder::new("upload");
        let updates = keeping(folder.0.join("cache"));
        let site = open_with(updates.clone());
        let host = site.address.trim_start_matches("http://");
        let file = |headers: &str, body: &[u8]| {
            let mut stream = TcpStream::connect(host).unwrap();
            send(&mut stream, host, "POST /api/file", headers, body);
            answer_of(stream)
        };
        // Longer than what the other requests may have.
        let mut archive = good(&folder.0, "v9");
        archive.resize(archive.len().max(10_240), 0);
        // Another website's page cannot send this type.
        assert_eq!(file(JSON, &archive).0, 415);
        assert_eq!(file("Content-Type: text/plain\r\n", &archive).0, 415);
        let (status, answer) = file(FILE, &archive);
        assert_eq!(status, 409);
        assert!(answer.contains("Turn on maintenance mode"), "{answer}");
        updates.maintain(true).unwrap();
        let (status, answer) = file(FILE, &archive);
        assert_eq!(status, 200, "{answer}");
        assert!(answer.contains(r#""file":{"version":"v9","step":"ready""#));
        let drop = r#"{"what":"drop_file"}"#;
        let (status, answer) = ask(&site, "POST", "/api/update", JSON, drop);
        assert_eq!(status, 200);
        assert!(answer.contains(r#""file":null"#));
        assert!(file(FILE, b"").1.contains("no NavBridge archive"));
    }

    #[test]
    fn another_network_gets_nothing() {
        // This computer's address is not on the phone's network.
        let handler = Handler {
            link: Link::new([192, 168, 44, 2], [255, 255, 255, 0]),
            core: stand_in(),
            updates: none(),
            opened: Arc::default(),
        };
        let server = Server::open("127.0.0.1:0".parse().unwrap(), move |request| {
            handler.answer(request)
        })
        .unwrap();
        let site = Site {
            link: Link::new([192, 168, 44, 2], [255, 255, 255, 0]),
            address: format!("http://{}", server.address),
            opened: Arc::default(),
            _server: server,
        };
        assert_eq!(ask(&site, "GET", "/", "", "").0, 403);
        assert_eq!(ask(&site, "GET", "/api/state", JSON, "").0, 403);
        assert_eq!(ask(&site, "POST", "/api/set", JSON, "{}").0, 403);
    }
}
