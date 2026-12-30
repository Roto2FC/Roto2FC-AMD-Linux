// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later
// From Coroq 1.6.0, hooks/console_pace.rs: only the light probes. PENGVIN_SONDAS=1 turns it on.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering::Acquire};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

mod beat;
mod light;
mod probes;
mod title;
mod view;

use beat::{Beat, Pace, Rule, Seen, Step};
use light::{Change, Light};
use title::{KNOWN, Title, UPDATE, UPDATE_ENTRY};

/// Which picture of a repeating pattern this is; only Coroq's frame pacing reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Turn(u32, u32);

impl Turn {
    fn new(place: u32, of: u32) -> Option<Turn> {
        (place < of).then_some(Turn(place, of))
    }
}

struct State {
    beat: Beat,
    light: Light,
    rule: Rule,
    since: Option<Instant>,
    ran: u32,
    rested: u32,
}

static UPDATE_BODY: AtomicUsize = AtomicUsize::new(0);
static TITLE: OnceLock<Title> = OnceLock::new();
static STATE: Mutex<State> =
    Mutex::new(State { beat: Beat::new(), light: Light::new(), rule: Rule::of_rank(0), since: None, ran: 0, rested: 0 });

unsafe fn title_has(base: usize, known: &[(usize, &[u8])]) -> Result<(), String> {
    let same = |rva: usize, bytes: &[u8]| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) == bytes };
    known.iter().find(|&&(rva, bytes)| !same(rva, bytes)).map_or(Ok(()), |(rva, _)| Err(format!("other code at title+{rva:#x}")))
}

fn near_data(at: usize, len: usize) -> Result<usize, String> {
    if len > pengvin_linux::mem::PAGE {
        return Err("too much data".into());
    }
    pengvin_loader::near::emit_near_with_data("the light probes' own numbers", at, at..at + 5, |_, _| Some(vec![0xCC]))
        .map(|(_, data)| data)
        .ok_or_else(|| "no memory in reach of the title's code".into())
}

/// # Safety
/// As [`pengvin_loader::detour::patch`], for each edit; all are checked before the first is written.
unsafe fn patch_all(edits: &[(usize, &[u8], &[u8])]) -> Result<(), String> {
    for (at, old, _) in edits {
        if unsafe { std::slice::from_raw_parts(*at as *const u8, old.len()) } != *old {
            return Err(format!("other code at {at:#x}"));
        }
    }
    edits.iter().try_for_each(|(at, old, new)| unsafe { pengvin_loader::detour::patch(*at, old, new) }.map_err(|e| e.to_string()))
}

extern "win64" fn update() {
    let original: extern "win64" fn() = unsafe { std::mem::transmute(UPDATE_BODY.load(Acquire)) };
    let (Some(&title), Some(probes)) = (TITLE.get(), probes::placed()) else { return original() };
    let now = Instant::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = &mut *state;
    state.beat.halves_sooner(true);
    state.beat.begins(now);
    let (cut, rays) = unsafe { (title.cut(), title.rays()) };
    state.beat.settles(now, cut, rays);
    let look = state.beat.may_rest(now);
    let light = unsafe { state.light.changes(title, look) };
    let unsettled = light == Change::Whole || unsafe { probes.unsettled() };
    let wanted_now = light == Change::Lamp || unsafe { probes.wanted_now() };
    let step = state.rule.choose(now, &state.beat, Seen { on: true, unsettled, wanted_now, ..Seen::default() });
    let stands_for = state.rule.stands_for(now, &state.beat, step);
    match step {
        Step::Rest => {
            unsafe { probes.rest() };
            state.rested += 1;
        }
        Step::Run(_) => {
            unsafe {
                probes.looks_after(stands_for);
                probes.run(original);
            }
            state.ran += 1;
        }
    }
    state.rule.did(now, step);
    if now.saturating_duration_since(*state.since.get_or_insert(now)) >= Duration::from_secs(15) {
        tracing::info!(ran = state.ran, rested = state.rested, "console pace: the light probes in 15 s");
        (state.since, state.ran, state.rested) = (Some(now), 0, 0);
    }
}

unsafe fn place(base: usize) -> Result<(), String> {
    unsafe {
        title_has(base, &KNOWN)?;
        probes::place(base)?;
        pengvin_loader::detour::detour(base + UPDATE, &UPDATE_ENTRY, &[], update as *const () as usize, &UPDATE_BODY)
    }
    .map_err(|e| format!("title+{UPDATE:#x}: {e}"))?;
    STATE.lock().unwrap_or_else(|e| e.into_inner()).beat.keeps_to(Pace::Consoles);
    let _ = TITLE.set(Title(base));
    Ok(())
}

/// # Safety
/// The supported retail image is mapped at `base` and none of its code runs yet.
pub(super) unsafe fn install(base: usize) {
    if std::env::var_os("PENGVIN_SONDAS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    match unsafe { place(base) } {
        Ok(()) => tracing::info!("console pace: the light probes keep the console's pace (PENGVIN_SONDAS=1)"),
        Err(why) => tracing::warn!("console pace: {why}: everything is made in every picture"),
    }
}
