//! Recent bytes of append-only run logs. Publish only after a successful
//! flush. The file remains authoritative on cache misses and after restart.
use smelter_protocol::LogChunk;
use std::{collections::VecDeque, sync::Mutex};

const RUNS: usize = 128;
const BYTES: usize = 16 * 1024;

struct Tail {
    id: String,
    end: u64,
    text: String,
}

#[derive(Default)]
pub(super) struct Tails(Mutex<VecDeque<Tail>>);

impl Tails {
    pub fn publish(&self, id: &str, end: u64, text: &str) {
        let mut tails = self.0.lock().unwrap();
        let mut tail = tails
            .iter()
            .position(|t| t.id == id)
            .and_then(|i| tails.remove(i))
            .unwrap_or_else(|| {
                if tails.len() == RUNS {
                    tails.pop_front();
                }
                Tail {
                    id: id.into(),
                    end: 0,
                    text: String::with_capacity(BYTES),
                }
            });
        // Keep contiguous bytes only. On overflow start a fresh window
        // instead of moving a full buffer on every short write.
        if tail.end != end - text.len() as u64 || tail.text.len() + text.len() > BYTES {
            tail.text.clear();
        }
        let start = text.ceil_char_boundary(text.len().saturating_sub(BYTES));
        tail.text.push_str(&text[start..]);
        tail.end = end;
        tails.push_back(tail);
    }

    pub fn read(&self, id: &str, offset: u64) -> Option<LogChunk> {
        let tails = self.0.lock().unwrap();
        let tail = tails.iter().find(|t| t.id == id)?;
        let start = tail.end - tail.text.len() as u64;
        let index = usize::try_from(offset.checked_sub(start)?).ok()?;
        Some(LogChunk {
            text: tail.text.get(index..)?.to_owned(),
            next: tail.end,
            eof: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_is_in_bytes_and_gaps_fall_back_to_file() {
        let tails = Tails::default();
        tails.publish("a", 2, "α");
        tails.publish("a", 4, "β");
        assert_eq!(tails.read("a", 0).unwrap().text, "αβ");
        assert!(tails.read("a", 1).is_none());
        assert_eq!(tails.read("a", 2).unwrap().text, "β");
        let empty = tails.read("a", 4).unwrap();
        assert!(empty.eof && empty.next == 4 && empty.text.is_empty());
        assert!(tails.read("a", 5).is_none());
        tails.publish("a", 7, "z");
        assert!(tails.read("a", 0).is_none());
        assert_eq!(tails.read("a", 6).unwrap().text, "z");
    }

    #[test]
    fn both_bounds_preserve_utf8_and_offsets() {
        let tails = Tails::default();
        let large = "α".repeat(BYTES / 2) + "!";
        tails.publish("a", large.len() as u64, &large);
        assert!(tails.read("a", 0).is_none());
        assert_eq!(tails.read("a", 2).unwrap().text, large[2..]);
        for i in 0..RUNS {
            tails.publish(&i.to_string(), 1, "x");
        }
        assert!(tails.read("a", 2).is_none());
        assert_eq!(tails.read("0", 0).unwrap().text, "x");
    }
}
