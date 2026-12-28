//! Estimated visible reply throughput. Native text deltas have no token counts;
//! four Unicode scalar values per token is a rough, model-independent estimate.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const BASELINE_BURST: Duration = Duration::from_millis(40);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const WINDOW: Duration = Duration::from_secs(3);
const MIN_SPAN: Duration = Duration::from_secs(1);
const FRESHNESS: Duration = Duration::from_secs(2);
const CHARS_PER_TOKEN: f64 = 4.;

pub const DETAIL_KEY: &str = "output_rate";

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
pub struct Estimate {
    tokens_per_second: u32,
    levels: [u8; 4],
}

impl Estimate {
    pub fn label(self) -> String {
        match self.tokens_per_second {
            0 => "<1 tok/s".into(),
            1..=999 => format!("~{} tok/s", self.tokens_per_second),
            _ => "~999+ tok/s".into(),
        }
    }

    pub fn accessible_label(self) -> String {
        match self.tokens_per_second {
            0 => "Estimated output below one token per second".into(),
            1 => "Estimated output about one token per second".into(),
            2..=999 => format!(
                "Estimated output about {} tokens per second",
                self.tokens_per_second
            ),
            _ => "Estimated output above 999 tokens per second".into(),
        }
    }

    pub fn levels(self) -> [u8; 4] {
        self.levels.map(|level| level.min(6))
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct Sample {
    pub(crate) turn: String,
    pub(crate) item: String,
    pub(crate) estimate: Estimate,
}

pub(crate) struct Reading {
    pub(crate) sample: Sample,
    pub(crate) expires: Instant,
}

impl Reading {
    pub(crate) fn received(sample: Sample, now: Instant) -> Self {
        Self {
            sample,
            expires: now + FRESHNESS,
        }
    }
}

pub(crate) struct Stream {
    turn: String,
    item: String,
    total: usize,
    last_text: Instant,
    points: VecDeque<(Instant, usize)>,
    levels: [u8; 4],
    pending: Option<Estimate>,
}

impl Stream {
    pub(crate) fn new(turn: &str, item: &str, now: Instant) -> Self {
        Self {
            turn: turn.into(),
            item: item.into(),
            total: 0,
            last_text: now,
            points: VecDeque::from([(now, 0)]),
            levels: [0; 4],
            pending: None,
        }
    }

    pub(crate) fn continues(&self, turn: &str, item: &str, now: Instant) -> bool {
        self.turn == turn && self.item == item && now.duration_since(self.last_text) < FRESHNESS
    }

    pub(crate) fn observe(&mut self, text: &str, now: Instant) -> bool {
        self.total += text.chars().count();
        self.last_text = now;
        let (last_at, last_total) = *self.points.back().expect("stream baseline");
        let interval = now.duration_since(last_at);
        if interval < SAMPLE_INTERVAL {
            // Deliveries in the first bucket can be buffered. Keep them outside the
            // measured interval, and never treat each fragment as one token.
            if self.points.len() == 1 && interval < BASELINE_BURST {
                self.points[0].1 = self.total;
            }
            return false;
        }
        self.points.push_back((now, self.total));
        while now.duration_since(self.points[0].0) > WINDOW {
            self.points.pop_front();
        }
        let (start, initial_total) = self.points[0];
        let elapsed = now.duration_since(start);
        if elapsed >= MIN_SPAN && self.points.len() >= 3 {
            let rate = |chars: usize, time: Duration| {
                chars as f64 / (CHARS_PER_TOKEN * time.as_secs_f64())
            };
            let recent = rate(self.total - last_total, interval);
            self.levels.rotate_left(1);
            self.levels[3] = ((recent / 5.) as u32).saturating_add(1).ilog2().min(5) as u8 + 1;
            self.pending = Some(Estimate {
                tokens_per_second: rate(self.total - initial_total, elapsed).round() as u32,
                levels: self.levels,
            });
            true
        } else {
            false
        }
    }

    pub(crate) fn take(&mut self, now: Instant) -> Option<Sample> {
        let estimate = self.pending.take()?;
        (now.duration_since(self.last_text) < FRESHNESS).then(|| Sample {
            turn: self.turn.clone(),
            item: self.item.clone(),
            estimate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_arrival_sets_a_baseline_and_live_samples_are_bounded() {
        let start = Instant::now();
        let mut stream = Stream::new("turn", "reply", start);
        stream.observe(&"x".repeat(4096), start);
        stream.observe("buffered", start + Duration::from_millis(25));
        assert!(stream.take(start).is_none());

        let half = start + SAMPLE_INTERVAL;
        stream.observe(&"é".repeat(80), half);
        assert!(stream.take(half).is_none());

        let second = start + MIN_SPAN;
        stream.observe(&"x".repeat(80), second);
        let sample = stream.take(second).unwrap();
        assert_eq!(sample.estimate.label(), "~40 tok/s");
        assert_eq!(sample.estimate.levels(), [0, 0, 0, 4]);
        assert!(stream.take(second).is_none());
        assert!(!stream.continues("turn", "another reply", second));
        assert!(!stream.continues("turn", "reply", second + FRESHNESS));

        for tick in 3..24 {
            stream.observe("more", start + SAMPLE_INTERVAL * tick);
        }
        assert_eq!(stream.points.len(), 7);
        assert!(
            stream
                .take(start + SAMPLE_INTERVAL * 23 + FRESHNESS)
                .is_none()
        );
    }
}
