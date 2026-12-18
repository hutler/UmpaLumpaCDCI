//! Opt-in benchmark instrumentation. Match a flush to the exact byte cursor
//! of the response, using one monotonic clock. Never store command output.
use axum::http::HeaderValue;
use std::{collections::HashMap, sync::Mutex, time::Instant};

struct Flush {
    end: u64,
    flushed: Instant,
    write_us: u128,
}

pub(super) struct Timing {
    pub mode: &'static str,
    latest: Mutex<HashMap<String, Flush>>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            mode: match std::env::var("SMELTER_BENCH_LOG_LOOKUP").as_deref() {
                Ok("writer") => "writer",
                Ok("reader") => "reader",
                _ => "tail",
            },
            latest: Mutex::default(),
        }
    }
}

impl Timing {
    pub fn record(&self, id: &str, end: u64, start: Instant) {
        let flushed = Instant::now();
        let mut map = self.latest.lock().unwrap();
        if map.len() >= 1024 && !map.contains_key(id) {
            return;
        }
        map.insert(
            id.to_owned(),
            Flush {
                end,
                flushed,
                write_us: (flushed - start).as_micros(),
            },
        );
    }

    pub fn header(&self, id: &str, end: u64, start: Instant, found: Instant) -> HeaderValue {
        let ready = Instant::now();
        let lookup = (found - start).as_micros();
        let read = (ready - found).as_micros();
        let map = self.latest.lock().unwrap();
        let text = match map.get(id) {
            Some(f) if f.end == end && f.flushed <= ready => {
                let age = (ready - f.flushed).as_micros();
                format!("{lookup},{read},{age},{}", f.write_us)
            }
            _ => format!("{lookup},{read},-1,-1"),
        };
        HeaderValue::from_str(&text).expect("numeric timing")
    }
}
