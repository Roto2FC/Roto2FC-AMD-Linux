//! What the stretches say of each option, for the option's own help in the menu.

use std::time::Duration;

use super::turns::{LENGTH, Stretch};

/// Below this many comparisons an option is not judged, and below this many frames a stretch is not used.
const FEWEST: usize = 8;
const FEWEST_FRAMES: u32 = 20;
/// Of a mean of [`FEWEST`] or more, how many of its standard errors hold it 19 times in 20.
const ERRORS: f64 = 2.3;
/// A change this small is not seen, once it is sure that it is no larger.
const UNSEEN: f64 = 0.02;

/// A stretch with an option turned, against the two beside it.
#[derive(Clone, Copy, Debug)]
struct Pair {
    /// The frame's time with the option over the time without it, less 1.
    change: f64,
    without_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Few,
    Gives,
    Takes,
    Nothing,
    Unsure,
}

#[derive(Debug)]
pub(super) struct Results {
    /// The last two stretches, and whether the option turned in each ran then.
    last: [Option<(Stretch, bool)>; 2],
    pairs: Vec<Vec<Pair>>,
    /// Comparisons left out: a cap held the frames, so what an option saves did not show.
    capped: usize,
    played: Duration,
}

fn ms(stretch: &Stretch) -> f64 {
    stretch.spent.as_secs_f64() * 1000.0 / f64::from(stretch.frames.max(1))
}

fn held(stretch: &Stretch) -> bool {
    let cap = stretch.cap_ns as f64 / 1e6;
    cap > 9.0 && ms(stretch) < cap * 1.03
}

impl Results {
    pub const fn new() -> Self {
        Self { last: [None; 2], pairs: Vec::new(), capped: 0, played: Duration::ZERO }
    }

    pub fn played(&self) -> Duration {
        self.played
    }

    /// `turned` in `now` is the option's place among all; `with`: it ran, else the settings have it and it was taken out.
    pub fn take(&mut self, now: Stretch, with: bool) {
        self.played += LENGTH;
        if let [Some((before, _)), Some((turned, with))] = self.last
            && let (None, Some(option), None) = (before.turned, turned.turned, now.turned)
            && turned.number == before.number + 1
            && now.number == turned.number + 1
        {
            let all = [before, turned, now];
            if all.iter().any(held) {
                self.capped += 1;
            } else if all.iter().all(|stretch| stretch.frames >= FEWEST_FRAMES) {
                let beside = (ms(&before) + ms(&now)) / 2.0;
                let (with_ms, without_ms) = if with { (ms(&turned), beside) } else { (beside, ms(&turned)) };
                if self.pairs.len() <= option {
                    self.pairs.resize_with(option + 1, Vec::new);
                }
                self.pairs[option].push(Pair { change: with_ms / without_ms - 1.0, without_ms });
            }
        }
        self.last = [self.last[1], Some((now, with))];
    }

    /// The results so far, those that change the frames in a line each, the best first; `None` before there are any.
    pub fn told(&self, label: impl Fn(usize) -> &'static str) -> Option<String> {
        let mut judged: Vec<_> = self
            .pairs
            .iter()
            .enumerate()
            .filter(|(_, pairs)| !pairs.is_empty())
            .map(|(option, pairs)| (option, judge(pairs)))
            .collect();
        if judged.is_empty() {
            return (self.capped != 0).then(|| "Así no se puede comparar: hay un límite de fps puesto. Quítalo y juega otro rato.".to_owned());
        }
        judged.sort_by(|(_, (a, _)), (_, (b, _))| b.total_cmp(a));
        let alone = judged.len() == 1;
        let mut told = format!("Resultado con {} min de juego:", (self.played.as_secs() + 30) / 60);
        for (option, (fps, verdict)) in &judged {
            let says = match verdict {
                Verdict::Gives => "DA FPS",
                Verdict::Takes => "QUITA FPS",
                _ => continue,
            };
            told.push_str(&format!("\n{}: {} fps. {says}", label(*option), signed(*fps)));
        }
        for (verdict, says) in [
            (Verdict::Nothing, "No se nota"),
            (Verdict::Unsure, if alone { "Sin seguridad, juega más" } else { "Dudosas, pruébalas solas" }),
            (Verdict::Few, "Faltan datos, juega más"),
        ] {
            let of: Vec<_> = judged.iter().filter(|(_, (_, one))| *one == verdict).map(|(option, _)| label(*option)).collect();
            if !of.is_empty() {
                told.push_str(&format!("\n{says}: {}", of.join(", ")));
            }
        }
        if self.capped != 0 {
            told.push_str("\nHubo ratos con un límite de fps: no cuentan.");
        }
        Some(told)
    }
}

/// The fps an option gives, and how sure that is.
fn judge(pairs: &[Pair]) -> (f64, Verdict) {
    let n = pairs.len();
    let mut changes: Vec<f64> = pairs.iter().map(|pair| pair.change).collect();
    changes.sort_by(f64::total_cmp);
    // One load or one explosion in ten may not decide: the ends are left out of the mean.
    let cut = n / 10;
    let kept = &changes[cut..n - cut];
    let mean = kept.iter().sum::<f64>() / kept.len() as f64;
    let (low, high) = (kept[0], kept[kept.len() - 1]);
    let pulled_in = || changes.iter().map(|change| change.clamp(low, high));
    let middle = pulled_in().sum::<f64>() / n as f64;
    let spread = (pulled_in().map(|change| (change - middle).powi(2)).sum::<f64>() / n.saturating_sub(1).max(1) as f64).sqrt();
    let error = ERRORS * spread / ((1.0 - 2.0 * cut as f64 / n as f64) * (n as f64).sqrt());
    let without = pairs.iter().map(|pair| pair.without_ms).sum::<f64>() / n as f64;
    let fps = 1000.0 / (without * (1.0 + mean)) - 1000.0 / without;
    let verdict = match () {
        () if n < FEWEST => Verdict::Few,
        () if mean + error < 0.0 => Verdict::Gives,
        () if mean - error > 0.0 => Verdict::Takes,
        () if error < UNSEEN => Verdict::Nothing,
        () => Verdict::Unsure,
    };
    (fps, verdict)
}

fn signed(fps: f64) -> String {
    format!("{fps:+.1}").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABELS: [&str; 3] = ["Una", "Otra", "Nada"];

    /// Plays `rounds` of three options whose frames take `effects` more, over a scene that drifts, each frame time off by
    /// up to `noise`.
    fn play(rounds: u64, effects: [f64; 3], noise: f64, cap_ns: u64, with: bool) -> Results {
        let mut results = Results::new();
        let mut seed = 9_u64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 2001) as f64 / 1000.0 - 1.0
        };
        for number in 0..rounds * 6 + 1 {
            let turned = (number % 2 == 1).then(|| (number / 2) as usize % 3);
            let scene = 27.0 + 3.0 * (number as f64 / 9.0).sin();
            // The option runs in its stretch, or in all the others.
            let effect = turned.map_or(0.0, |option| effects[option]);
            let ms = scene * (1.0 + if with { effect } else { -effect }) * (1.0 + noise * random());
            let frames = (2500.0 / ms) as u32;
            let spent = Duration::from_secs_f64(ms * f64::from(frames) / 1000.0);
            results.take(Stretch { number, turned, frames, spent, longest: spent, cap_ns }, with && turned.is_some());
        }
        results
    }

    fn verdicts(results: &Results) -> Vec<Verdict> {
        results.pairs.iter().map(|pairs| judge(pairs).1).collect()
    }

    #[test]
    fn what_gives_frames_what_takes_them_and_what_does_nothing_are_told_apart() {
        for with in [true, false] {
            let results = play(14, [-0.08, 0.06, 0.0], 0.02, 7_692_308, with);
            assert_eq!(verdicts(&results), [Verdict::Gives, Verdict::Takes, Verdict::Nothing], "with {with}");
            let told = results.told(|option| LABELS[option]).unwrap();
            let lines: Vec<_> = told.lines().collect();
            assert!(lines[0].starts_with("Resultado con ") && lines[1].starts_with("Una: +"), "{told}");
            assert!(lines[1].ends_with(" fps. DA FPS") && lines[2].ends_with(" fps. QUITA FPS"), "{told}");
            assert!(lines[2].starts_with("Otra: -") && lines[3..] == ["No se nota: Nada"], "{told}");
        }
    }

    #[test]
    fn few_or_noisy_comparisons_are_not_sold_as_a_gain() {
        let few = play(4, [-0.2, 0.0, 0.0], 0.0, 0, true);
        assert_eq!(verdicts(&few), [Verdict::Few; 3]);
        let told = few.told(|option| LABELS[option]).unwrap();
        assert!(told.ends_with("\nFaltan datos, juega más: Una, Nada, Otra") || told.ends_with("\nFaltan datos, juega más: Una, Otra, Nada"), "{told}");
        assert!(play(9, [-0.01, 0.0, 0.0], 0.15, 0, true).pairs.iter().all(|pairs| judge(pairs).1 != Verdict::Gives));
    }

    #[test]
    fn under_a_cap_nothing_is_compared() {
        // Held at 40 fps: the frames take as long as the cap says.
        let mut results = Results::new();
        for number in 0..9 {
            let turned = (number % 2 == 1).then_some(0);
            let spent = Duration::from_millis(2500);
            results.take(Stretch { number, turned, frames: 100, spent, longest: spent, cap_ns: 25_000_000 }, turned.is_some());
        }
        assert_eq!((results.capped, results.pairs.len()), (4, 0));
        assert!(results.told(|option| LABELS[option]).unwrap().contains("límite de fps"));
        assert_eq!(Results::new().told(|option| LABELS[option]), None);
    }

    #[test]
    fn stretches_with_a_pause_between_are_no_neighbours() {
        let mut results = Results::new();
        let of = |number, turned| Stretch {
            number,
            turned,
            frames: 100,
            spent: Duration::from_millis(2500),
            longest: Duration::ZERO,
            cap_ns: 0,
        };
        for (number, turned) in [(0, None), (1, Some(0)), (4, None), (5, Some(1)), (6, None)] {
            results.take(of(number, turned), turned.is_some());
        }
        assert_eq!(results.pairs.iter().map(Vec::len).collect::<Vec<_>>(), [0, 1]);
    }
}
