//! GPSD owns USB discovery and receiver protocol negotiation; never probe unrelated serial ports.
use navbridge_common::{GnssSnapshot, GnssStatus, Position, Satellites};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, RwLock,
    },
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};

/// Below this speed, GNSS heading is noise rather than the direction of travel.
const MIN_BEARING_SPEED: f64 = 1.0;
/// A reading older than this no longer describes the receiver's fix.
const MAX_AGE: Duration = Duration::from_secs(5);
/// How long a reading stands in where GPSD's next reports leave it out.
const KEPT: Duration = Duration::from_millis(1500);

/// A position from the receiver, in degrees, metres and metres per second.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub latitude: f64,
    pub longitude: f64,
    /// Horizontal error estimate.
    pub accuracy: Option<f64>,
    /// Above the WGS84 ellipsoid, as Android expects; 3D fixes only.
    pub altitude: Option<f64>,
    pub speed: Option<f64>,
    /// Degrees from true north, only while moving.
    pub bearing: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GnssUpdate {
    /// Whether GPSD reports a receiver.
    Receiver(bool),
    Fix(Fix),
    /// An NMEA sentence, as GPSD gives it while a receiver is selected: only
    /// when asked for. GPSD makes them from the receiver's own protocol, with
    /// its time. Its lines do not name their device: the board has one
    /// receiver at a time, so they are the selected receiver's.
    Nmea(String),
}

pub struct GnssService {
    snapshot: Arc<RwLock<GnssSnapshot>>,
    /// The fixes per second to ask the receiver for; 0 leaves its own.
    rate_hz: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl GnssService {
    /// `updates` hears when a receiver comes and goes, and gets every fix;
    /// with `nmea`, every NMEA sentence too. With `rate_hz`, GPSD is asked
    /// to set the receiver to it whenever the receiver runs at another rate.
    pub fn start(
        nmea: bool,
        rate_hz: Option<u32>,
        updates: impl Fn(GnssUpdate) + Send + 'static,
    ) -> Self {
        let snapshot = Arc::new(RwLock::new(GnssSnapshot::default()));
        let rate_hz = Arc::new(AtomicU32::new(rate_hz.unwrap_or(0)));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, wanted, stopped) = (snapshot.clone(), rate_hz.clone(), stop.clone());
        let worker = thread::spawn(move || {
            let mut outage = Outage::default();
            let mut present = false;
            let mut receiver = |now_present: bool| {
                if now_present != present {
                    present = now_present;
                    updates(GnssUpdate::Receiver(present));
                }
            };
            while !stopped.load(Ordering::Relaxed) {
                let mut state = Receiver::default();
                // The receiver and rate GPSD was last asked for: once each,
                // should the receiver keep its own.
                let mut asked: Option<(String, u32)> = None;
                let result = (|| -> io::Result<()> {
                    let mut socket = TcpStream::connect_timeout(
                        &"127.0.0.1:2947".parse().unwrap(),
                        Duration::from_millis(500),
                    )?;
                    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
                    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
                    socket.write_all(if nmea {
                        b"?WATCH={\"enable\":true,\"json\":true,\"nmea\":true};\n".as_slice()
                    } else {
                        b"?WATCH={\"enable\":true,\"json\":true};\n".as_slice()
                    })?;
                    let mut pending = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !stopped.load(Ordering::Relaxed) {
                        match socket.read(&mut chunk) {
                            Ok(0) => {
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "GPSD closed the connection",
                                ))
                            }
                            Ok(n) => {
                                pending.extend_from_slice(&chunk[..n]);
                                while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                                    if let Some(sentence) = sentence(&pending[..end]) {
                                        if !state.selected.is_empty() {
                                            updates(GnssUpdate::Nmea(sentence));
                                        }
                                    } else if let Ok(report) =
                                        serde_json::from_slice(&pending[..end])
                                    {
                                        // Its first report since a problem ends it.
                                        if let Some(problem) = outage.ended() {
                                            info!(%problem, "GPSD answers again");
                                        }
                                        let fix = state.report(&report, Instant::now());
                                        receiver(!state.selected.is_empty());
                                        if let Some(fix) = fix {
                                            updates(GnssUpdate::Fix(fix));
                                        }
                                    }
                                    pending.drain(..=end);
                                }
                                if pending.len() > 65536 {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        "GPSD sent a line over 64 KiB",
                                    ));
                                }
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) => {}
                            Err(e) => return Err(e),
                        }
                        state.expire(Instant::now());
                        *shared.write().unwrap() = state.data.clone();
                        let hz = wanted.load(Ordering::Relaxed);
                        if state.selected.is_empty() {
                            asked = None;
                        } else if asked != Some((state.selected.clone(), hz)) {
                            if let Some(request) = state.rate_request(hz) {
                                info!(hz, receiver = state.selected, "GNSS receiver rate");
                                socket.write_all(request.as_bytes())?;
                                asked = Some((state.selected.clone(), hz));
                            }
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    // Once, not at every retry.
                    if outage.failed(&e) {
                        warn!(%e, "GPSD unavailable; trying again every second");
                    }
                }
                receiver(false);
                *shared.write().unwrap() = GnssSnapshot {
                    status: GnssStatus::Unavailable,
                    ..Default::default()
                };
                for _ in 0..10 {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        Self {
            snapshot,
            rate_hz,
            stop,
            worker: Some(worker),
        }
    }
    pub fn snapshot(&self) -> GnssSnapshot {
        self.snapshot.read().unwrap().clone()
    }
    /// Asks GPSD for this rate, now and whenever the receiver comes back.
    pub fn set_rate(&self, hz: u32) {
        self.rate_hz.store(hz, Ordering::Relaxed);
    }
}
impl Drop for GnssService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
/// Why GPSD could not be read, as last logged: each new reason is logged
/// once rather than at every retry, and so is the end of it.
#[derive(Default)]
struct Outage(Option<String>);
impl Outage {
    /// GPSD failed: whether `why` differs from the reason last logged.
    fn failed(&mut self, why: &io::Error) -> bool {
        let why = why.to_string();
        let new = self.0.as_deref() != Some(why.as_str());
        self.0 = Some(why);
        new
    }
    /// GPSD answers: the problem that ended, if one was logged.
    fn ended(&mut self) -> Option<String> {
        self.0.take()
    }
}

#[derive(Default)]
struct Receiver {
    devices: BTreeMap<String, String>,
    /// Each receiver's seconds between fixes, as GPSD reports them.
    cycles: BTreeMap<String, f64>,
    selected: String,
    data: GnssSnapshot,
    tpv: Option<Instant>,
    field_times: [Option<Instant>; 4],
    sky: Option<Instant>,
    hdop: Option<Instant>,
    /// The accuracy, altitude, speed and track last reported, and when.
    kept: [Option<(f64, Instant)>; 4],
}
impl Receiver {
    fn select(&mut self) {
        if !self.devices.contains_key(&self.selected) {
            self.selected = self.devices.keys().next().cloned().unwrap_or_default();
            self.data = GnssSnapshot::default();
            self.tpv = None;
            self.field_times = [None; 4];
            self.sky = None;
            self.hdop = None;
        }
        self.data.receiver = self.devices.get(&self.selected).cloned();
        self.data.rate_hz = self.cycles.get(&self.selected).map(|cycle| 1.0 / cycle);
        if self.selected.is_empty() {
            self.data.status = GnssStatus::NotDetected;
        } else if self.tpv.is_none() {
            self.data.status = GnssStatus::Waiting;
        }
    }
    fn device(&mut self, v: &Value) {
        let Some(path) = v["path"].as_str() else {
            return;
        };
        if v["activated"].as_f64() == Some(0.0) {
            self.devices.remove(path);
            self.cycles.remove(path);
        } else {
            if let Some(cycle) = number(v, "cycle").filter(|c| *c > 0.0) {
                self.cycles.insert(path.into(), cycle);
            }
            let driver = v["driver"].as_str().unwrap_or("GNSS");
            let port = path.rsplit('/').next().unwrap_or(path);
            if driver != "GNSS" || !self.devices.contains_key(path) {
                self.devices
                    .insert(path.into(), format!("{driver} ({port})"));
            }
        }
    }
    /// GPSD's request to set the selected receiver to `hz`, if it runs at
    /// another rate: "?DEVICE={"path":"/dev/ttyACM0","cycle":0.2};".
    fn rate_request(&self, hz: u32) -> Option<String> {
        let rate = self.data.rate_hz?;
        if hz == 0 || (rate - f64::from(hz)).abs() < 0.01 * f64::from(hz) {
            return None;
        }
        let device = serde_json::json!({"path": self.selected, "cycle": 1.0 / f64::from(hz)});
        Some(format!("?DEVICE={device};\n"))
    }
    fn clear_fix(&mut self) {
        self.field_times = [None; 4];
        self.data.position = None;
        self.data.altitude_m = None;
        self.data.speed_kmh = None;
        self.data.utc = None;
    }
    /// Applies a GPSD report, and returns the fix it carries from the
    /// selected receiver, if any.
    fn report(&mut self, v: &Value, now: Instant) -> Option<Fix> {
        match v["class"].as_str().unwrap_or("") {
            // As when the receiver keeps its own rate.
            "ERROR" => warn!(message = v["message"].as_str(), "GPSD refused a request"),
            "DEVICES" => {
                self.devices.clear();
                self.cycles.clear();
                if let Some(devices) = v["devices"].as_array() {
                    for d in devices {
                        self.device(d);
                    }
                }
                self.select();
            }
            "DEVICE" => {
                self.device(v);
                self.select();
            }
            "TPV" | "SKY" => {
                let path = v["device"].as_str()?;
                if self.selected.is_empty() {
                    self.device(&serde_json::json!({"path":path}));
                    self.select();
                }
                if path != self.selected {
                    return None;
                }
                if v["class"] == "TPV" {
                    // TPV fields can arrive in separate reports. Only supplied
                    // fields refresh their age; explicit fix loss clears all.
                    self.expire(now);
                    self.tpv = Some(now);
                    let mode = v["mode"].as_u64().unwrap_or(0);
                    self.data.status = match mode {
                        2 => GnssStatus::Fix2d,
                        3 => GnssStatus::Fix3d,
                        _ => GnssStatus::NoFix,
                    };
                    if mode < 2 {
                        self.clear_fix();
                    }
                    if mode == 2 {
                        self.data.altitude_m = None;
                        self.field_times[1] = None;
                    }
                    if mode >= 2 {
                        if let (Some(latitude), Some(longitude)) =
                            (number(v, "lat"), number(v, "lon"))
                        {
                            if (-90.0..=90.0).contains(&latitude)
                                && (-180.0..=180.0).contains(&longitude)
                            {
                                self.field_times[0] = Some(now);
                                self.data.position = Some(Position {
                                    latitude,
                                    longitude,
                                });
                            }
                        }
                        if let Some(speed) = number(v, "speed").filter(|s| *s >= 0.0) {
                            self.field_times[2] = Some(now);
                            self.data.speed_kmh = Some(speed * 3.6);
                        }
                        if let Some(time) = v["time"].as_str() {
                            self.data.utc = Some(time.into());
                            self.field_times[3] = Some(now);
                        }
                        if mode == 3 {
                            if let Some(alt) = number(v, "altMSL") {
                                self.field_times[1] = Some(now);
                                self.data.altitude_m = Some(alt);
                            }
                        }
                    }
                    return self.fix(v, mode, now);
                } else {
                    let sats = v["satellites"].as_array();
                    let count = |key: &str| v[key].as_u64().map(|n| n as u32);
                    let used = count("uSat").or_else(|| {
                        sats.map(|s| s.iter().filter(|s| s["used"] == true).count() as u32)
                    });
                    let visible = count("nSat").or_else(|| sats.map(|s| s.len() as u32));
                    // GPSD can send satellite and DOP-only SKY reports separately.
                    // Missing fields do not invalidate the last observation or refresh its age.
                    if let (Some(used), Some(visible)) = (used, visible) {
                        self.data.satellites = Some(Satellites { used, visible });
                        self.sky = Some(now);
                    }
                    if let Some(hdop) = number(v, "hdop").filter(|n| *n > 0.0) {
                        self.data.hdop = Some(hdop);
                        self.hdop = Some(now);
                    }
                }
            }
            _ => {}
        }
        None
    }
    /// The fix in a TPV report, when it carries a valid position. GPSD can
    /// report a second several times, as each sentence comes, with only what
    /// it has so far: a reading left out is the last one given, while fresh.
    fn fix(&mut self, v: &Value, mode: u64, now: Instant) -> Option<Fix> {
        let (latitude, longitude) = (number(v, "lat")?, number(v, "lon")?);
        if mode < 2 || !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude)
        {
            return None;
        }
        let given = [
            number(v, "eph").or_else(|| Some(number(v, "epx")?.hypot(number(v, "epy")?))),
            number(v, "altHAE"),
            number(v, "speed").filter(|s| *s >= 0.0),
            number(v, "track"),
        ];
        let [accuracy, altitude, speed, track] = std::array::from_fn(|i| {
            if let Some(value) = given[i] {
                self.kept[i] = Some((value, now));
            }
            self.kept[i]
                .filter(|(_, at)| now.duration_since(*at) < KEPT)
                .map(|(value, _)| value)
        });
        Some(Fix {
            latitude,
            longitude,
            accuracy,
            altitude: altitude.filter(|_| mode == 3),
            speed,
            bearing: track.filter(|_| speed.is_some_and(|s| s >= MIN_BEARING_SPEED)),
        })
    }
    fn expire(&mut self, now: Instant) {
        let old = |at: Option<Instant>| at.is_some_and(|t| now.duration_since(t) > MAX_AGE);
        let [position, altitude, speed, utc] = self.field_times.map(old);
        if position {
            self.data.position = None;
        }
        if altitude {
            self.data.altitude_m = None;
        }
        if speed {
            self.data.speed_kmh = None;
        }
        if utc {
            self.data.utc = None;
        }
        for time in &mut self.field_times {
            if old(*time) {
                *time = None;
            }
        }
        if old(self.tpv) {
            self.clear_fix();
            self.data.status = GnssStatus::Stale;
        }
        if old(self.sky) {
            self.data.satellites = None;
        }
        if old(self.hdop) {
            self.data.hdop = None;
        }
    }
}
/// An NMEA sentence, as a line from GPSD: "$GPGGA,...*56".
fn sentence(line: &[u8]) -> Option<String> {
    let line = std::str::from_utf8(line).ok()?.trim();
    (line.starts_with('$') && line.chars().all(|c| c.is_ascii_graphic())).then(|| line.to_string())
}

fn number(v: &Value, key: &str) -> Option<f64> {
    v[key].as_f64().filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gpsd_problem_is_logged_once_and_so_is_its_end() {
        let refused = io::Error::from(io::ErrorKind::ConnectionRefused);
        let closed = io::Error::new(io::ErrorKind::UnexpectedEof, "GPSD closed the connection");
        let mut outage = Outage::default();
        assert_eq!(outage.ended(), None, "nothing had gone wrong");
        assert!(outage.failed(&refused));
        assert!(
            !outage.failed(&refused),
            "the same reason at the next retry"
        );
        assert!(outage.failed(&closed), "another reason");
        assert_eq!(
            outage.ended().as_deref(),
            Some("GPSD closed the connection")
        );
        assert_eq!(outage.ended(), None, "ended once");
        assert!(
            outage.failed(&closed),
            "a new outage, though for the same reason"
        );
    }
    #[test]
    fn nmea_lines_from_gpsd_are_told_from_its_reports() {
        let gga = "$GPGGA,123519.00,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*69";
        assert_eq!(
            sentence(format!("{gga}\r").as_bytes()).as_deref(),
            Some(gga)
        );
        assert_eq!(sentence(br#"{"class":"TPV","mode":3}"#), None);
        assert_eq!(sentence(b"$GPGGA,\x01*00"), None);
        assert_eq!(sentence(b"$GP \xff"), None);
    }
    use serde_json::json;
    fn satellites(used: u32, visible: u32) -> Option<Satellites> {
        Some(Satellites { used, visible })
    }
    fn position(latitude: f64, longitude: f64) -> Option<Position> {
        Some(Position {
            latitude,
            longitude,
        })
    }
    #[test]
    #[ignore = "requires a USB receiver managed by local GPSD"]
    fn live_gpsd_receiver() {
        let (tx, rx) = std::sync::mpsc::channel();
        let service = GnssService::start(true, None, move |update| {
            let _ = tx.send(update);
        });
        thread::sleep(Duration::from_secs(6));
        let snapshot = service.snapshot();
        let updates: Vec<_> = rx.try_iter().collect();
        let fixes = updates
            .iter()
            .filter(|u| matches!(u, GnssUpdate::Fix(_)))
            .count();
        let sentences = updates
            .iter()
            .filter(|u| matches!(u, GnssUpdate::Nmea(_)))
            .count();
        println!(
            "Receiver: {:?}; status: {:?}; satellites: {:?}; fixes passed on: {fixes}; NMEA sentences: {sentences}",
            snapshot.receiver, snapshot.status, snapshot.satellites
        );
        assert!(
            snapshot.receiver.is_some(),
            "GPSD did not report a receiver"
        );
        assert_eq!(updates.first(), Some(&GnssUpdate::Receiver(true)));
        assert!(
            snapshot.satellites.is_some()
                || matches!(
                    snapshot.status,
                    GnssStatus::NoFix | GnssStatus::Fix2d | GnssStatus::Fix3d
                ),
            "No decoded receiver reports"
        );
        if matches!(snapshot.status, GnssStatus::Fix2d | GnssStatus::Fix3d) {
            assert!(fixes > 0, "a fix was not passed on");
        }
    }
    #[test]
    fn complete_positions_from_the_selected_receiver_become_fixes() {
        let mut r = Receiver::default();
        let now = Instant::now();
        r.report(
            &json!({"class":"DEVICES","devices":[{"path":"a"},{"path":"b"}]}),
            now,
        );
        let tpv = json!({"class":"TPV","device":"a","mode":3,"lat":48.5,"lon":2.25,
            "altHAE":117.0,"altMSL":71.0,"eph":3.5,"speed":12.5,"track":90.0});
        assert_eq!(
            r.report(&tpv, now),
            Some(Fix {
                latitude: 48.5,
                longitude: 2.25,
                accuracy: Some(3.5),
                altitude: Some(117.0),
                speed: Some(12.5),
                bearing: Some(90.0),
            })
        );
        // Another receiver, no fix, or no position: nothing for the phone.
        for report in [
            json!({"class":"TPV","device":"b","mode":3,"lat":1.0,"lon":2.0}),
            json!({"class":"TPV","device":"a","mode":1,"lat":48.5,"lon":2.25}),
            json!({"class":"TPV","device":"a","mode":3,"speed":1.0}),
        ] {
            assert_eq!(r.report(&report, now), None);
        }
        // 2D: no altitude. Barely moving: no heading. No eph: from epx and epy.
        let slow = json!({"class":"TPV","device":"a","mode":2,"lat":48.5,"lon":2.25,
            "altHAE":117.0,"epx":3.0,"epy":4.0,"speed":0.2,"track":128.0});
        let fix = r.report(&slow, now).unwrap();
        assert_eq!(
            (fix.altitude, fix.bearing, fix.accuracy),
            (None, None, Some(5.0))
        );
    }
    #[test]
    fn a_report_that_leaves_readings_out_takes_the_last_ones_given() {
        let mut r = Receiver::default();
        let now = Instant::now();
        let whole = json!({"class":"TPV","device":"a","mode":3,"lat":48.5,"lon":2.25,
            "altHAE":117.0,"eph":3.5,"speed":12.5,"track":90.0});
        // As GPSD reports the next second's first sentence: the position alone.
        let partial = json!({"class":"TPV","device":"a","mode":3,"lat":48.5,"lon":2.26});
        let first = r.report(&whole, now).unwrap();
        assert_eq!(
            r.report(&partial, now + Duration::from_secs(1)),
            Some(Fix {
                longitude: 2.26,
                ..first
            })
        );
        // Not once they are old, as they were not given again.
        let late = r.report(&partial, now + Duration::from_secs(2)).unwrap();
        assert_eq!(
            (late.accuracy, late.altitude, late.speed, late.bearing),
            (None, None, None, None)
        );
    }
    #[test]
    fn partial_sky_reports_preserve_counts_without_extending_their_lifetime() {
        let mut r = Receiver::default();
        let now = Instant::now();
        r.report(
            &json!({"class":"SKY","device":"test","uSat":12,"nSat":25,"hdop":0.8}),
            now,
        );
        r.report(&json!({"class":"TPV","device":"test","mode":3}), now);
        r.report(
            &json!({"class":"SKY","device":"test","hdop":0.7}),
            now + Duration::from_secs(4),
        );
        assert_eq!(r.data.satellites, satellites(12, 25));
        r.expire(now + Duration::from_secs(6));
        assert_eq!(r.data.satellites, None);
        assert_eq!(r.data.hdop, Some(0.7));
        r.report(
            &json!({"class":"SKY","device":"test","satellites":[]}),
            now + Duration::from_secs(7),
        );
        assert_eq!(r.data.satellites, satellites(0, 0));
        r.expire(now + Duration::from_secs(10));
        assert_eq!(r.data.satellites, satellites(0, 0));
        assert_eq!(r.data.hdop, None);
    }

    #[test]
    fn fix_loss_partial_reports_and_staleness_clear_navigation() {
        let mut r = Receiver::default();
        let now = Instant::now();
        let fix = json!({"class":"TPV","device":"/dev/test","mode":3,"lat":48.0,"lon":2.0,"altMSL":100.0,"speed":10.0,"time":"2026-09-20T12:00:00Z"});
        r.report(&fix, now);
        assert_eq!(r.data.status, GnssStatus::Fix3d);
        assert_eq!(r.data.speed_kmh, Some(36.0));
        assert_eq!(r.data.altitude_m, Some(100.0));
        assert_eq!(r.data.utc.as_deref(), Some("2026-09-20T12:00:00Z"));
        r.report(
            &json!({"class":"TPV","device":"/dev/test","mode":1,"time":"2019-04-07T00:00:00Z"}),
            now,
        );
        assert_eq!(r.data.position, None);
        assert_eq!(r.data.utc, None);
        r.report(&fix, now);
        r.expire(now + Duration::from_secs(6));
        assert_eq!(r.data.position, None);
        assert_eq!(r.data.status, GnssStatus::Stale);
        r.report(&fix, now);
        r.report(&json!({"class":"TPV","device":"/dev/test","mode":2}), now);
        assert_eq!(r.data.position, position(48.0, 2.0));
        assert_eq!(r.data.altitude_m, None);
    }
    #[test]
    fn partial_tpv_preserves_fields_without_renewing_their_age() {
        let mut r = Receiver::default();
        let now = Instant::now();
        r.report(&json!({"class":"TPV","device":"a","mode":3,"lat":48.0,"lon":2.0,"altMSL":100,"speed":10,"time":"2026-09-20T12:00:00Z"}), now);
        r.report(
            &json!({"class":"TPV","device":"a","mode":3,"speed":20}),
            now + Duration::from_secs(4),
        );
        assert_eq!(r.data.position, position(48.0, 2.0));
        assert_eq!(r.data.altitude_m, Some(100.0));
        assert_eq!(r.data.speed_kmh, Some(72.0));
        r.expire(now + Duration::from_secs(6));
        assert_eq!(r.data.position, None);
        assert_eq!(r.data.altitude_m, None);
        assert_eq!(r.data.utc, None);
        assert_eq!(r.data.speed_kmh, Some(72.0));
        r.report(
            &json!({"class":"TPV","device":"a","mode":1}),
            now + Duration::from_secs(7),
        );
        assert_eq!(r.data.speed_kmh, None);
    }

    #[test]
    fn devices_are_isolated_and_hotplug_clears_old_data() {
        let mut r = Receiver::default();
        let now = Instant::now();
        r.report(
            &json!({"class":"DEVICES","devices":[{"path":"a","driver":"u-blox"},{"path":"b"}]}),
            now,
        );
        r.report(
            &json!({"class":"TPV","device":"b","mode":3,"lat":1,"lon":2}),
            now,
        );
        assert_eq!(r.data.position, None);
        r.report(&json!({"class":"SKY","device":"a","satellites":[{"used":true},{"used":false}],"hdop":1.2}),now);
        assert_eq!(r.data.satellites, satellites(1, 2));
        assert_eq!(r.data.receiver.as_deref(), Some("u-blox (a)"));
        r.report(&json!({"class":"DEVICE","path":"a","activated":0}), now);
        assert_eq!(r.selected, "b");
        assert_eq!(r.data.satellites, None);
        r.report(&json!({"class":"DEVICE","path":"b","activated":0}), now);
        assert_eq!(r.data.status, GnssStatus::NotDetected);
        assert_eq!(r.data.receiver, None);
    }
    #[test]
    fn a_receiver_at_another_rate_is_asked_for_the_chosen_one() {
        let mut r = Receiver::default();
        let now = Instant::now();
        assert_eq!(r.rate_request(5), None, "no receiver");
        let path = "/dev/ttyACM0";
        r.report(
            &json!({"class":"DEVICES","devices":[{"path":path,"driver":"u-blox","cycle":1.0}]}),
            now,
        );
        assert_eq!(r.data.rate_hz, Some(1.0));
        assert_eq!(r.rate_request(0), None, "no rate chosen");
        assert_eq!(r.rate_request(1), None, "already at it");
        let request = r.rate_request(5).unwrap();
        let device = request
            .strip_prefix("?DEVICE=")
            .and_then(|r| r.strip_suffix(";\n"))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(device).unwrap(),
            json!({"path":path,"cycle":0.2})
        );
        // GPSD's answer: the receiver at 5 Hz.
        r.report(
            &json!({"class":"DEVICE","path":path,"driver":"u-blox","cycle":0.2}),
            now,
        );
        assert!((r.data.rate_hz.unwrap() - 5.0).abs() < 1e-9);
        assert_eq!(r.rate_request(5), None);
        // Unplugged: no rate until it is back.
        r.report(&json!({"class":"DEVICE","path":path,"activated":0}), now);
        assert_eq!(r.data.rate_hz, None);
    }
}
