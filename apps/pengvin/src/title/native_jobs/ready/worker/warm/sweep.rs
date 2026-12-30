//! The reader chooses a setting at each frame boundary. Only the learner counts samples.
use super::Event;
use std::time::Instant;

const LEADS: [usize; 8] = [0, 500, 1000, 1500, 2000, 2500, 3000, 4000];
pub(super) const CUTS: [f32; 5] = [0.1, 0.18, 0.25, 0.4, 0.6];

pub(super) struct Schedule {
    order: Vec<usize>,
    seed: u64,
    pub index: usize,
    frame: u64,
    first: u64,
}

impl Schedule {
    pub fn new(cuts: bool, seed: u64) -> Self {
        let n = if cuts { CUTS.len() } else { LEADS.len() };
        Self {
            order: (0..n).collect(),
            seed: seed | 1,
            index: 0,
            frame: 0,
            first: 0,
        }
    }

    pub fn lead(&self) -> usize {
        if self.order.len() == CUTS.len() {
            1000
        } else {
            LEADS[self.index]
        }
    }

    pub fn changed(&self) -> bool {
        (self.frame - self.first) % 32 == 0
    }

    pub fn advance(&mut self, frame: u64, time: u64) -> Option<Boundary> {
        if frame == self.frame {
            return None;
        }
        if self.frame == 0 {
            self.first = frame;
        }
        self.frame = frame;
        let offset = (frame - self.first) % 32;
        if offset == 0 {
            let block = ((frame - self.first) / 32) as usize % self.order.len();
            if block == 0 {
                let previous = self.order.clone();
                loop {
                    for i in (1..self.order.len()).rev() {
                        self.seed ^= self.seed << 13;
                        self.seed ^= self.seed >> 7;
                        self.seed ^= self.seed << 17;
                        self.order.swap(i, self.seed as usize % (i + 1));
                    }
                    if self.order != previous && self.order[0] != self.index {
                        break;
                    }
                }
            }
            self.index = self.order[block];
        }
        Some(Boundary {
            frame,
            time,
            row: (offset >= 4).then_some(self.index),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Boundary {
    frame: u64,
    time: u64,
    row: Option<usize>,
}

#[derive(Default, Clone, Copy)]
struct Total {
    frames: u64,
    us: u64,
    misses: f64,
    hits: f64,
}

pub(super) struct Report {
    cuts: bool,
    rows: [Total; 8],
    current: Option<Boundary>,
    open: Total,
    since: Instant,
    recent: std::collections::VecDeque<Boundary>,
}

impl Report {
    pub fn new(cuts: bool) -> Self {
        Self {
            cuts,
            rows: [Total::default(); 8],
            current: None,
            open: Total::default(),
            since: Instant::now(),
            recent: Default::default(),
        }
    }

    pub fn start(&mut self, next: Boundary) {
        if let Some(last) = self.current.replace(next) {
            if let Some(i) = last.row {
                let row = &mut self.rows[i];
                row.frames += 1;
                row.us += next.time - last.time;
                row.misses += self.open.misses;
                row.hits += self.open.hits;
            }
            self.open = Total::default();
            self.recent.push_back(last);
            if self.recent.len() > 64 {
                self.recent.pop_front();
            }
        }
    }

    // Rings can be drained after a change. Use the dated frame, never the drain time.
    pub fn sample(&mut self, frame: u64, event: Event, weight: f32) {
        let row = if self.current.is_some_and(|b| b.frame == frame) {
            &mut self.open
        } else if let Some(i) = self
            .recent
            .iter()
            .rev()
            .find(|b| b.frame == frame)
            .and_then(|b| b.row)
        {
            &mut self.rows[i]
        } else {
            return;
        };
        match event {
            Event::Miss => row.misses += f64::from(weight),
            Event::Hit => row.hits += f64::from(weight),
            Event::Code => {}
        }
    }

    pub fn log(&mut self) {
        if self.since.elapsed().as_secs() < 20 {
            return;
        }
        self.since = Instant::now();
        use std::fmt::Write;
        let mut table = String::new();
        let n = if self.cuts { CUTS.len() } else { LEADS.len() };
        for (i, row) in self.rows[..n].iter().enumerate() {
            let value = if self.cuts {
                CUTS[i] as f64
            } else {
                LEADS[i] as f64 / 1000.0
            };
            let count = row.frames.max(1) as f64;
            let _ = write!(
                table,
                " {value:.2}/{}/{:.2}/{:.2}/{:.3}",
                row.frames,
                row.misses / count,
                row.hits / count,
                row.us as f64 / count / 1000.0
            );
        }
        let axis = if self.cuts {
            "threshold@2ms"
        } else {
            "lead_ms"
        };
        tracing::info!(
            "warm sweep sim {axis}/frames/L3_miss_samples_pf/D2_0F_samples_pf/ms:{table}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_simulation_data_counts_after_warmup() {
        use super::super::{Learner, Model, Point};
        let mut learner = Learner {
            model: Some(Model::new(64)),
            report: Some(Report::new(false)),
            ..Learner::default()
        };
        let mut schedule = Schedule::new(false, 83);
        for frame in 41..=46 {
            let time = frame * 16000;
            let boundary = schedule.advance(frame, time).unwrap();
            assert_eq!(boundary.row.is_some(), frame >= 45);
            learner.report.as_mut().unwrap().start(boundary);
            learner.history.push_back(Point {
                frame,
                time,
                phase: 0.0,
            });
            learner.weighted(time * 1000, 64, Event::Miss, 1.5);
            learner.sample(time * 1000, 64, Event::Hit);
            learner.sample(time * 1000, 64, Event::Code);
            learner.date(time * 1000, 64, Event::Hit, false, 1.0);
            learner.date(time * 1000, 64, Event::Miss, false, 1.0);
        }
        let row = learner.report.unwrap().rows[schedule.index];
        assert_eq!((row.frames, row.misses, row.hits, row.us), (1, 1.5, 1.0, 16000));
    }

    #[test]
    fn complete_blocks_and_late_samples() {
        for cuts in [false, true] {
            let mut schedule = Schedule::new(cuts, 123);
            let mut report = Report::new(cuts);
            let n = schedule.order.len();
            let mut previous = Vec::new();
            for frame in 1..=64 * n as u64 + 1 {
                let boundary = schedule.advance(frame, frame * 16000).unwrap();
                assert!(schedule.advance(frame, 0).is_none());
                if (frame - 1) % (32 * n as u64) == 0 {
                    assert_ne!(previous, schedule.order);
                    previous = schedule.order.clone();
                }
                report.start(boundary);
                report.sample(frame, Event::Miss, 1.0);
                report.sample(frame, Event::Code, 1.0);
                report.sample(frame - 1, Event::Hit, 1.0);
            }
            for row in &report.rows[..n] {
                assert_eq!(
                    (row.frames, row.misses, row.hits, row.us),
                    (56, 56.0, 56.0, 56 * 16000)
                );
            }
        }
    }
}
