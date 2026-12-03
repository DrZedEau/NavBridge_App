use std::fs;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use navbridge_common::{MemoryUsage, SystemSnapshot};

use crate::config::AudioConfig;
use crate::services::audio::mixer::{ChosenLevels, Gain};
use crate::settings::Settings;

/// How often the module's figures and the codec are read.
const REFRESH: Duration = Duration::from_secs(1);

pub struct SystemService {
    snapshot: Arc<RwLock<SystemSnapshot>>,
    /// Levels for the codec, from the CD changer menu.
    gains: Option<Sender<(Gain, u8)>>,
    thread: Option<JoinHandle<()>>,
}

impl SystemService {
    /// `audio` names the codec whose rates and mixer levels are reported and
    /// set. Levels chosen in the menu are kept in `settings`, and set again
    /// whenever the codec appears, as a power cut can lose ALSA's own copy.
    pub fn start(audio: AudioConfig, settings: Arc<Settings>) -> Self {
        let snapshot = Arc::new(RwLock::new(SystemSnapshot::default()));
        let (gains, requests) = mpsc::channel();
        let snapshot_thread = Arc::clone(&snapshot);

        let thread = thread::spawn(move || {
            let mut previous_cpu = None;
            let mut levels = ChosenLevels::new(audio, settings);
            let mut next_refresh = Instant::now();
            loop {
                // Every REFRESH, whatever the menu asks in between.
                if Instant::now() >= next_refresh {
                    let next = collect(&mut previous_cpu, &mut levels);
                    if let Ok(mut guard) = snapshot_thread.write() {
                        *guard = next;
                    }
                    next_refresh = Instant::now() + REFRESH;
                }
                levels.keep_settled();
                let wake = levels
                    .keep_due()
                    .map_or(next_refresh, |due| due.min(next_refresh));
                match requests.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                    Ok((gain, percent)) => {
                        levels.set(gain, percent);
                        // Shown at once, where the codec has the level; the
                        // next refresh reads the mixer back.
                        if let Ok(mut guard) = snapshot_thread.write() {
                            let shown = match gain {
                                Gain::Speaker => &mut guard.audio.volume_percent,
                                Gain::Microphone => &mut guard.audio.microphone_percent,
                            };
                            if shown.is_some() {
                                *shown = Some(percent);
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        levels.keep();
                        return;
                    }
                }
            }
        });

        Self {
            snapshot,
            gains: Some(gains),
            thread: Some(thread),
        }
    }

    pub fn snapshot(&self) -> SystemSnapshot {
        self.snapshot.read().map(|s| s.clone()).unwrap_or_default()
    }

    /// Sets the codec's output volume or microphone gain, in percent; the
    /// snapshot shows it at once, and it is kept once it has settled.
    pub fn set_gain(&self, gain: Gain, percent: u8) {
        if let Some(gains) = &self.gains {
            let _ = gains.send((gain, percent.min(100)));
        }
    }
}

impl Drop for SystemService {
    fn drop(&mut self) {
        // The thread stops at its next wait.
        self.gains.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn collect(previous_cpu: &mut Option<(u64, u64)>, levels: &mut ChosenLevels) -> SystemSnapshot {
    let current = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|raw| cpu_times(&raw));
    let cpu = previous_cpu
        .take()
        .zip(current)
        .and_then(|(before, now)| cpu_percent(before, now));
    *previous_cpu = current;
    SystemSnapshot {
        cpu_percent: cpu,
        memory: read_memory(),
        cpu_temp_c: read_cpu_temp(),
        audio: levels.status(),
    }
}

// Aggregate across all cores; guest time is already included in user/nice.
fn cpu_times(raw: &str) -> Option<(u64, u64)> {
    let mut fields = raw.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let times = fields
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if times.len() < 4 {
        return None;
    }
    Some((
        times.iter().sum(),
        times[3] + times.get(4).copied().unwrap_or(0),
    ))
}

fn cpu_percent(before: (u64, u64), now: (u64, u64)) -> Option<f64> {
    let total = now.0.checked_sub(before.0)?;
    let idle = now.1.checked_sub(before.1)?;
    if total == 0 || idle > total {
        return None;
    }
    Some(100.0 * (total - idle) as f64 / total as f64)
}

fn read_memory() -> Option<MemoryUsage> {
    memory_usage(&fs::read_to_string("/proc/meminfo").ok()?)
}

fn memory_usage(raw: &str) -> Option<MemoryUsage> {
    let get = |name| {
        raw.lines().find_map(|line| {
            let mut parts = line.split_whitespace();
            (parts.next()? == name)
                .then(|| parts.next()?.parse::<u64>().ok())
                .flatten()
        })
    };
    let total = get("MemTotal:")?;
    let available = get("MemAvailable:")?;
    if total == 0 || available > total {
        return None;
    }
    Some(MemoryUsage {
        used_kib: total - available,
        total_kib: total,
    })
}

/// In °C.
fn read_cpu_temp() -> Option<f32> {
    fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .map(|milli| milli / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cpu_usage_excludes_guest_double_counting_and_counts_iowait_as_idle() {
        assert_eq!(
            cpu_times("cpu 10 5 15 60 10 0 0 0 9 2\ncpu0 1"),
            Some((100, 70))
        );
        assert_eq!(cpu_percent((100, 70), (200, 130)), Some(40.0));
        assert_eq!(cpu_percent((100, 70), (100, 70)), None);
        assert_eq!(cpu_percent((100, 70), (90, 65)), None);
    }
    #[test]
    fn ram_uses_available_memory_and_handles_missing_values() {
        assert_eq!(
            memory_usage("MemTotal: 8388608 kB\nMemAvailable: 6291456 kB"),
            Some(MemoryUsage {
                used_kib: 2_097_152,
                total_kib: 8_388_608
            })
        );
        assert_eq!(memory_usage("MemTotal: 8388608 kB"), None);
    }
}
