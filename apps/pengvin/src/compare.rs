//! `title.compare_live`: while it is on, the live options of the test build are turned one after another, a few seconds
//! each, between stretches of the settings as they are; the log says how long the frames of each stretch took, and the
//! option's own help in the menu what each option gives.
//! Neighbours share the scene, so what an option gives shows in one sitting; two runs differ by what happened in them.

mod results;
mod turns;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use pengvin_gpu::settings::FrameAhead;
use pengvin_gpu::topology::SendCores;
use pengvin_probe::Mutex;
use serde::de::DeserializeOwned;

use crate::settings;
use results::Results;
use turns::{Stretch, Turns};

/// A comparison ends by itself after this much play: one forgotten would go on turning things for good.
const ENOUGH: Duration = Duration::from_secs(15 * 60);

/// What `title.compare_live` compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareLive {
    #[default]
    Off,
    All,
    // The rest in the order of `OPTIONS`.
    FrameAheadTail,
    FrameAheadWhole,
    SendCores,
    MainOnFast,
    QuickHandoffs,
    ShareTasks,
    FastSimulation,
    SteadySimulation,
    UnseenSimulation,
    Together,
    CacheFlush,
    CutsInUse,
    CutsWaiting,
}

pengvin_core::choices!(rows CompareLive {
    CompareLive::Off => "No",
    CompareLive::All => "Todas",
    CompareLive::FrameAheadTail => "Adelantar un poco",
    CompareLive::FrameAheadWhole => "Adelantar entero",
    CompareLive::SendCores => "Envío rápido",
    CompareLive::MainOnFast => "Juego en rápidos",
    CompareLive::QuickHandoffs => "Relevo rápido",
    CompareLive::ShareTasks => "Repartir tareas",
    CompareLive::FastSimulation => "Simulación rápida",
    CompareLive::SteadySimulation => "Simulación en tiroteos",
    CompareLive::UnseenSimulation => "Solo lo que no ves",
    CompareLive::Together => "Todo a la vez",
    CompareLive::CacheFlush => "Sin volcar la caché",
    CompareLive::CutsInUse => "Mejoras de serie",
    CompareLive::CutsWaiting => "Mejoras sin estrenar",
});

struct Live {
    /// As the log names it.
    name: &'static str,
    /// Whether the settings have it now.
    on: fn() -> bool,
    /// Runs with it or without it, whatever the settings have.
    turn: fn(bool),
    /// Runs as the settings have it.
    back: fn(),
}

const OPTIONS: [Live; CompareLive::ALL.len() - 2] = [
    Live {
        name: "adelantar_un_poco",
        on: || ahead() == FrameAhead::Tail,
        turn: |with| pengvin_gpu::pacing::set_frame_ahead(if with { FrameAhead::Tail } else { FrameAhead::Own }),
        back: || pengvin_gpu::pacing::set_frame_ahead(ahead()),
    },
    Live {
        name: "adelantar_entero",
        on: || ahead() == FrameAhead::Whole,
        turn: |with| pengvin_gpu::pacing::set_frame_ahead(if with { FrameAhead::Whole } else { FrameAhead::Own }),
        back: || pengvin_gpu::pacing::set_frame_ahead(ahead()),
    },
    Live {
        name: "envio_rapido",
        on: || cores() != SendCores::Slow,
        turn: |with| pengvin_gpu::topology::set_send_cores(if with { SendCores::Sender } else { SendCores::Slow }),
        back: || pengvin_gpu::topology::set_send_cores(cores()),
    },
    Live {
        name: "juego_en_rapidos",
        on: main_on_fast,
        turn: pengvin_gpu::topology::set_main_on_fast,
        back: || pengvin_gpu::topology::set_main_on_fast(main_on_fast()),
    },
    Live {
        name: "relevo_rapido",
        on: quick_handoffs,
        turn: pengvin_linux::wait::stay_awake,
        back: || pengvin_linux::wait::stay_awake(quick_handoffs()),
    },
    Live {
        name: "repartir_tareas",
        on: share_tasks,
        turn: crate::title::set_share_tasks,
        back: || crate::title::set_share_tasks(share_tasks()),
    },
    Live {
        name: "simulacion_rapida",
        on: fast_simulation,
        turn: crate::title::set_fast_simulation,
        back: || crate::title::set_fast_simulation(fast_simulation()),
    },
    Live {
        // Nothing by itself: it is compared with the fast simulation it belongs to.
        name: "simulacion_en_tiroteos",
        on: || fast_simulation() && steady_simulation(),
        turn: |with| {
            crate::title::set_fast_simulation(with);
            crate::title::set_steady_simulation(with);
        },
        back: || {
            crate::title::set_fast_simulation(fast_simulation());
            crate::title::set_steady_simulation(steady_simulation());
        },
    },
    Live {
        name: "solo_lo_que_no_ves",
        on: || fast_simulation() && unseen_simulation(),
        turn: |with| {
            crate::title::set_fast_simulation(with);
            crate::title::set_unseen_simulation(with);
        },
        back: || {
            crate::title::set_fast_simulation(fast_simulation());
            crate::title::set_unseen_simulation(unseen_simulation());
        },
    },
    Live { name: "todo_a_la_vez", on: || false, turn: turn_together, back: back_together },
    Live {
        name: "sin_volcar_cache",
        on: skip_cache_flush,
        turn: crate::stream_pager::set_skip_cache_flush,
        back: || crate::stream_pager::set_skip_cache_flush(skip_cache_flush()),
    },
    Live {
        name: "mejoras_de_serie",
        on: || true,
        turn: |with| pengvin_core::cuts::turn(false, with),
        back: pengvin_core::cuts::turn_back,
    },
    Live {
        name: "mejoras_sin_estrenar",
        on: || false,
        turn: |with| pengvin_core::cuts::turn(true, with),
        back: pengvin_core::cuts::turn_back,
    },
];

/// How many [`CompareLive::All`] compares. The last three it leaves out: whether the picture stays right with them has to
/// be watched for on its own, and the last one's have not run in the title yet.
const ALL: usize = OPTIONS.len() - 3;

/// Those turned on together: several gains too small to be seen alone may add up. One way of drawing ahead is among them,
/// and no more helpers, which take a core from the others.
const TOGETHER: std::ops::Range<usize> = 1..8;

fn turn_together(with: bool) {
    for option in &OPTIONS[TOGETHER] {
        (option.turn)(with);
    }
}

fn back_together() {
    for option in &OPTIONS[TOGETHER] {
        (option.back)();
    }
}

/// `key` as it was last picked in this run, else as the launch read it.
fn now<T: DeserializeOwned + Default>(key: &str, launched: T) -> T {
    crate::pengvin_menu::applied(key).map_or(launched, |value| value.and_then(|v| v.try_into().ok()).unwrap_or_default())
}

fn ahead() -> FrameAhead {
    now("display.frame_ahead", settings::get().display.frame_ahead)
}

fn cores() -> SendCores {
    now("display.send_cores", settings::get().display.send_cores)
}

fn main_on_fast() -> bool {
    now("display.main_on_fast", settings::get().display.main_on_fast)
}

fn quick_handoffs() -> bool {
    now("display.quick_handoffs", settings::get().display.quick_handoffs)
}

fn share_tasks() -> bool {
    now("title.share_tasks", settings::get().title.share_tasks)
}

fn fast_simulation() -> bool {
    now("title.fast_simulation", settings::get().title.fast_simulation)
}

fn unseen_simulation() -> bool {
    now("title.unseen_simulation", settings::get().title.unseen_simulation)
}

fn steady_simulation() -> bool {
    now("title.steady_simulation", settings::get().title.steady_simulation)
}

fn skip_cache_flush() -> bool {
    now("title.skip_cache_flush", settings::get().title.skip_cache_flush)
}

static ASKED: AtomicU8 = AtomicU8::new(CompareLive::Off as u8);
static RUNS: AtomicBool = AtomicBool::new(false);
/// Of the comparison that runs, or of the last one.
static RESULTS: Mutex<Results> = Mutex::new(Results::new());
static RUN: Mutex<Run> = Mutex::new(Run { asked: CompareLive::Off, turns: Turns::new(), turned: None });

struct Run {
    /// What `turns` are of.
    asked: CompareLive,
    turns: Turns,
    /// The option turned now, by its place in [`OPTIONS`].
    turned: Option<usize>,
}

pub(crate) fn set(asked: CompareLive) {
    ASKED.store(asked as u8, Ordering::Relaxed);
    tracing::info!(?asked, "live compare set");
}

/// The options compared, by their places in [`OPTIONS`].
fn compared(asked: CompareLive) -> std::ops::Range<usize> {
    match asked as usize {
        0 => 0..0,
        1 => 0..ALL,
        one => one - 2..one - 1,
    }
}

/// What the comparison says so far, for the menu.
pub(crate) fn told() -> Option<String> {
    let results = RESULTS.lock().ok()?;
    let mut told = results.told(|option| CompareLive::ALL[option + 2].label())?;
    if results.played() >= ENOUGH {
        told.push_str("\nHa terminado: todo vuelve a estar como lo tenías.");
    }
    Some(told)
}

/// Once as each frame of the title begins.
pub(crate) fn frame(playing: impl FnOnce() -> bool) {
    let asked = CompareLive::at(ASKED.load(Ordering::Relaxed).into());
    if asked == CompareLive::Off && !RUNS.load(Ordering::Relaxed) {
        return;
    }
    let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if run.asked != asked {
        if let Some(old) = run.turned.take() {
            (OPTIONS[old].back)();
        }
        *run = Run { asked, turns: Turns::new(), turned: None };
        RUNS.store(asked != CompareLive::Off, Ordering::Relaxed);
        if asked != CompareLive::Off {
            *RESULTS.lock().unwrap_or_else(|e| e.into_inner()) = Results::new();
        }
    }
    let compared = compared(asked);
    if compared.is_empty() {
        return;
    }
    let cap_ns = pengvin_gpu::pacing::policy().interval();
    if let Some(told) = run.turns.frame(Instant::now(), playing(), cap_ns, compared.len()) {
        let turned = told.turned.map(|at| compared.start + at);
        let option = turned.map(|at| &OPTIONS[at]);
        // Turned: the other way round than the settings have it.
        let with = option.is_some_and(|option| !(option.on)());
        let ms = |spent: Duration| spent.as_secs_f64() * 1000.0;
        tracing::info!(
            number = told.number,
            option = option.map_or("como_esta", |option| option.name),
            with,
            frames = told.frames,
            ms = format_args!("{:.3}", ms(told.spent) / f64::from(told.frames.max(1))),
            longest_ms = format_args!("{:.1}", ms(told.longest)),
            cap_ms = format_args!("{:.2}", told.cap_ns as f64 / 1e6),
            "live compare: a stretch"
        );
        let mut results = RESULTS.lock().unwrap_or_else(|e| e.into_inner());
        results.take(Stretch { turned, ..told }, with);
        if results.played() >= ENOUGH {
            // The next frame gives the settings back. A choice made meanwhile stays.
            let _ = ASKED.compare_exchange(asked as u8, CompareLive::Off as u8, Ordering::Relaxed, Ordering::Relaxed);
            tracing::info!("live compare: enough was played, so it ends");
        }
    }
    let turned = run.turns.turned(compared.len()).map(|at| compared.start + at);
    if turned != run.turned {
        if let Some(old) = run.turned {
            (OPTIONS[old].back)();
        }
        if let Some(new) = turned {
            let option = &OPTIONS[new];
            (option.turn)(!(option.on)());
        }
        run.turned = turned;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_choice_compares_its_own_option() {
        assert!(compared(CompareLive::Off).is_empty());

        let alone = |asked| OPTIONS[compared(asked)].iter().map(|option| option.name).collect::<Vec<_>>();
        assert_eq!(alone(CompareLive::FrameAheadTail), ["adelantar_un_poco"]);
        assert_eq!(alone(CompareLive::MainOnFast), ["juego_en_rapidos"]);
        assert_eq!(alone(CompareLive::SteadySimulation), ["simulacion_en_tiroteos"]);
        assert_eq!(alone(CompareLive::UnseenSimulation), ["solo_lo_que_no_ves"]);
        assert_eq!(alone(CompareLive::Together), ["todo_a_la_vez"]);
        assert_eq!(alone(CompareLive::CacheFlush), ["sin_volcar_cache"]);
        assert_eq!(alone(CompareLive::CutsInUse), ["mejoras_de_serie"]);
        assert_eq!(alone(CompareLive::CutsWaiting), ["mejoras_sin_estrenar"]);
        assert_eq!(alone(CompareLive::All).last(), Some(&"todo_a_la_vez"));
        assert_eq!((OPTIONS[TOGETHER.start].name, OPTIONS[TOGETHER.end - 1].name), ("adelantar_entero", "simulacion_en_tiroteos"));
    }
}
