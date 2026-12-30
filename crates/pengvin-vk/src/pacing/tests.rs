use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;

const MS: u64 = 1_000_000;
const THIRTY: u64 = 33_333_334;

/// A clock that moves only when slept on.
struct Hand(Arc<AtomicU64>);

impl Clock for Hand {
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn sleep_until(&self, t: u64) {
        self.0.fetch_max(t, Ordering::Relaxed);
    }

    fn qpc(&self) -> u64 {
        self.0.load(Ordering::Relaxed) / 100
    }
}

fn policy_at(start: u64) -> (Policy, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(start));
    let policy = Policy::with(Box::new(Hand(now.clone())));
    policy.set_asked(Some(THIRTY));
    (policy, now)
}

#[test]
fn a_flip_wait_ends_once_its_token_s_present_is_handed_over_and_then_once_the_card_is_done_with_it() {
    let (policy, _) = policy_at(1_000 * MS);
    let token = policy.origin(0, POLL, || 5);
    let reached = |done: bool| move |_: (u64, u64), _: Option<u64>| done;
    assert_eq!(policy.flip(9, INFINITE, 0, reached(false)), S_OK, "an unknown token: at once");
    assert_eq!(policy.flip(token, 0, 0, reached(true)), TIMEOUT, "a poll before its present was handed over");
    policy.present_done(token, true, Some((1, 2)));
    assert_eq!(policy.flip(token, INFINITE, 0, reached(false)), TIMEOUT, "handed over, the card not done in time");
    assert_eq!(policy.flip(token, INFINITE, 0, reached(true)), S_OK, "handed over and the card done");
    let dropped = policy.origin(0, POLL, || 6);
    policy.present_done(dropped, false, Some((1, 3)));
    assert_eq!(policy.flip(dropped, INFINITE, 0, reached(false)), S_OK, "a present dropped: at once");
}

#[test]
fn a_flip_wait_waits_until_every_present_authorised_before_it_is_settled_on_the_screen() {
    let (policy, _) = policy_at(1_000 * MS);
    let token = policy.origin(0, POLL, || 5);
    policy.present_done(token, true, Some((1, 2)));
    let no_point = policy.origin(0, POLL, || 6);
    policy.present_done(no_point, true, None);
    policy.authorize(0);
    let (told, ended) = std::sync::mpsc::channel();
    let short = [("zero timeout", 0, 0), ("poll flag", INFINITE, POLL), ("short timeout", 1, 0)];
    let reached = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for (_, ms, flags) in short {
                let res = policy.flip(token, ms, flags, |_, _| {
                    reached.store(true, Ordering::Relaxed);
                    true
                });
                told.send(res).unwrap();
            }
        });
        for (case, _, _) in short {
            assert_eq!(ended.recv_timeout(std::time::Duration::from_millis(200)), Ok(TIMEOUT), "{case}");
        }
        assert!(!reached.load(Ordering::Relaxed), "unsettled timeout does not query the card");
        for (wait_token, ms) in [(no_point, INFINITE), (token, 1_000)] {
            let (policy, told) = (&policy, &told);
            s.spawn(move || told.send(policy.flip(wait_token, ms, 0, |_, _| true)).unwrap());
        }
        assert!(ended.recv_timeout(std::time::Duration::from_millis(5)).is_err(), "a present authorised is not settled yet");
        policy.settled();
        for _ in 0..2 {
            assert_eq!(ended.recv_timeout(std::time::Duration::from_millis(200)), Ok(S_OK), "settled: it ends, not at its cap");
        }
    });
}

#[test]
fn a_frame_ahead_begins_a_few_submits_before_its_own_end_or_once_the_one_before_is_done() {
    use crate::settings::FrameAhead::{Own, Tail, Whole};
    let (policy, _) = policy_at(1_000 * MS);
    let five = policy.origin(0, POLL, || 5);
    policy.present_done(five, true, Some((1, 20)));
    let six = policy.origin(0, POLL, || 6);
    policy.present_done(six, true, Some((1, 31)));
    // (the choice, frames allowed on the card, the point the flip wait of six waits for)
    for (ahead, frames, want) in [(Own, 1, (1, 31)), (Tail, 2, (1, 31 - TAIL_SUBMITS)), (Whole, 2, (1, 20)), (Own, 1, (1, 31))] {
        policy.set_ahead(ahead);
        assert_eq!((policy.ahead(), policy.frames_on_card()), (ahead, frames));
        let mut at = None;
        let reached = |point: (u64, u64), _: Option<u64>| {
            at = Some(point);
            true
        };
        assert_eq!(policy.flip(six, INFINITE, 0, reached), S_OK);
        assert_eq!(at, Some(want), "{ahead:?}");
    }
}

#[test]
fn a_frame_of_few_submits_never_begins_the_next_before_the_one_before_it_is_done() {
    let (policy, _) = policy_at(1_000 * MS);
    policy.set_ahead(crate::settings::FrameAhead::Tail);
    let five = policy.origin(0, POLL, || 5);
    policy.present_done(five, true, Some((1, 20)));
    let six = policy.origin(0, POLL, || 6);
    policy.present_done(six, true, Some((1, 23)));
    let mut at = None;
    let reached = |point: (u64, u64), _: Option<u64>| {
        at = Some(point);
        true
    };
    assert_eq!(policy.flip(six, INFINITE, 0, reached), S_OK);
    assert_eq!(at, Some((1, 20)));
}

#[test]
fn a_frame_that_begins_near_its_own_end_still_waits_for_its_present_to_be_handed_over() {
    let (policy, _) = policy_at(1_000 * MS);
    policy.set_ahead(crate::settings::FrameAhead::Tail);
    let five = policy.origin(0, POLL, || 5);
    assert_eq!(policy.flip(five, 0, 0, |_, _| true), TIMEOUT, "not handed over");
    policy.present_done(five, true, Some((1, 2)));
    let mut at = None;
    let reached = |point: (u64, u64), _: Option<u64>| {
        at = Some(point);
        true
    };
    assert_eq!(policy.flip(five, INFINITE, 0, reached), S_OK);
    assert_eq!(at, Some((1, 0)), "a run's first submits: nothing before them");
}

/// Presents until `end`, each `work` after its frame's pace wait returned, and the longest and the last step.
fn play(policy: &Policy, now: &Arc<AtomicU64>, frame: &mut u64, work: u64, end: u64) -> (u64, u64) {
    let (mut longest, mut last) = (0, 0);
    while now.load(Ordering::Relaxed) < end {
        *frame += 1;
        let before = policy.state().last_present;
        policy.pace_sim_origin(*frame);
        now.fetch_add(work, Ordering::Relaxed);
        policy.authorize(0);
        policy.settled();
        if before != 0 {
            last = now.load(Ordering::Relaxed) - before;
            longest = longest.max(last);
        }
    }
    (longest, last)
}

#[test]
fn the_armed_cap_glides_the_presents_down_and_back_with_no_frame_held_longer_than_its_rate() {
    const START: u64 = 1_000 * MS;
    const WORK: u64 = 18 * MS;
    let (policy, now) = policy_at(START);
    policy.set_display(Display { refresh: 5_555_556, variable: true, surface: 1 });
    // 130 fps asked, 55 reached: the title's own work paces it.
    policy.set_asked(Some(7_692_308));
    policy.set_armed_cap(ArmedCapSettings { enabled: true, ..ArmedCapSettings::default() });
    policy.player(|| Doing::OnFoot { armed: false });
    let mut frame = 0;
    assert_eq!(play(&policy, &now, &mut frame, WORK, START + 2_000 * MS), (WORK, WORK));

    let press = now.load(Ordering::Relaxed);
    policy.armed_cap_shoulders(true, false);
    let (longest, last) = play(&policy, &now, &mut frame, WORK, press + 400 * MS);
    assert!(longest <= 33_333_334, "{longest}");
    assert!((33_333_333..=33_333_334).contains(&last), "at its rate 0.4 s after the press: {last}");
    policy.armed_cap_shoulders(false, false);
    policy.player(|| Doing::OnFoot { armed: true });
    let armed = now.load(Ordering::Relaxed);
    assert_eq!(play(&policy, &now, &mut frame, WORK, armed + 5_000 * MS).1, last);
    // A frame of the burst, 31 ms of work, still goes out on time: this is what the cap is for.
    let at = now.load(Ordering::Relaxed);
    assert_eq!(play(&policy, &now, &mut frame, 31 * MS, at + 1).1, last);

    policy.player(|| Doing::OnFoot { armed: false });
    let away = now.load(Ordering::Relaxed);
    assert_eq!(play(&policy, &now, &mut frame, WORK, away + 2_400 * MS).1, last);
    assert_eq!(play(&policy, &now, &mut frame, WORK, away + 7_000 * MS).1, WORK, "free again");
    assert_eq!(policy.interval(), 7_692_308);
}

#[test]
fn the_armed_cap_leaves_menus_benchmarks_and_a_switched_off_run_alone() {
    let (policy, now) = policy_at(1_000 * MS);
    policy.set_asked(Some(0));
    policy.player(|| unreachable!("nothing is read while it is off"));
    policy.armed_cap_shoulders(true, false);
    policy.authorize(0);
    assert_eq!(policy.interval(), 0);

    policy.set_armed_cap(ArmedCapSettings { enabled: true, ..ArmedCapSettings::default() });
    policy.player(|| Doing::OnFoot { armed: true });
    let mut frame = 0;
    play(&policy, &now, &mut frame, 10 * MS, 3_000 * MS);
    assert_eq!(policy.interval(), 33_333_333);
    policy.set_benchmark_uncapped(true);
    assert_eq!(policy.interval(), 0);
    policy.set_benchmark_uncapped(false);
    policy.set_menu_refresh(5_555_556);
    policy.set_menu_open(true);
    assert_eq!(policy.interval(), 5_555_556);
    policy.set_menu_open(false);
    // In a car: at once, no way up.
    policy.player(|| Doing::Driving);
    policy.authorize(0);
    assert_eq!(policy.interval(), 0);
}

#[test]
fn a_missed_35_is_eased_to_30_and_the_benchmark_is_left_alone() {
    let (policy, now) = policy_at(1_000 * MS);
    policy.set_asked(Some(0));
    policy.set_armed_cap(ArmedCapSettings { enabled: true, fps: 35.0, ..ArmedCapSettings::default() });
    policy.set_cap_rescue(true);
    policy.player(|| Doing::OnFoot { armed: true });
    let mut frame = 0;
    // 40 fps of work keeps 35.
    play(&policy, &now, &mut frame, 25 * MS, 6_000 * MS);
    assert_eq!(policy.interval(), 28_571_429);
    // 32 fps of work does not.
    play(&policy, &now, &mut frame, 31_250_000, 12_000 * MS);
    assert_eq!(policy.interval(), 33_333_333);
    policy.set_benchmark_uncapped(true);
    assert_eq!(policy.interval(), 0);
}
