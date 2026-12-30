// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

use super::title::Title;

const INDOORS: usize = 0xAB4_BE0C;
const BUILDING: usize = 0x9F1_48D8;
const ROOM: usize = 0x9E5_813C;
const LIGHTNING: usize = 0x9AA_CAC0;
const CLOCK_STEP_S: usize = 0x8D7_A990;
const LAMPS: usize = 0x6B5_2050;
const LAMPS_COUNT: usize = 0x88C_D814;
const CAMERAS: usize = 0xA94_BBB0;
const CAMERA_IN_USE: usize = 0xA21_0D10;

const LAMP: usize = 0x3D0;
const MOST_LAMPS: usize = 0x180;
const LAMP_FIXTURE: usize = 0x288;
const LAMP_LEFT_IT: usize = 0x366;
const CAMERA: usize = 0x730;
const CAMERA_PLACE: usize = 0xF0;

const HURRIED_CLOCK_S: u32 = 5;
const NEAR_M: f32 = 40.0;
const LOOKED_AT_M: f32 = 50.0;
const SAME_M: f32 = 1.5;

type Place = [f32; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Nothing,
    Lamp,
    Whole,
}

pub(super) struct Light {
    indoors: u32,
    room: (usize, u32),
    looked: bool,
    before: Vec<(Place, bool)>,
    now: Vec<(Place, bool)>,
}

fn within(a: Place, b: Place, reach_m: f32) -> bool {
    a.into_iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>() <= reach_m * reach_m
}

fn one_is_new(lamps: &[(Place, bool)], known: &[(Place, bool)]) -> bool {
    let (mut met, mut next) = ([false; MOST_LAMPS], 0);
    lamps.iter().any(|&(place, near)| {
        let found = (0..known.len())
            .map(|k| (next + k) % known.len())
            .find(|&k| !met[k] && within(known[k].0, place, SAME_M));
        if let Some(k) = found {
            (met[k], next) = (true, k + 1);
        }
        near && found.is_none()
    })
}

pub(super) unsafe fn camera(title: Title) -> usize {
    let in_use = unsafe { title.read::<u32>(CAMERA_IN_USE) } as usize & 1;
    CAMERAS + in_use * CAMERA
}

impl Light {
    pub(super) const fn new() -> Light {
        Light { indoors: 0, room: (0, 0), looked: false, before: Vec::new(), now: Vec::new() }
    }

    pub(super) unsafe fn changes(&mut self, title: Title, look: bool) -> Change {
        let (indoors, room) = unsafe { (title.read(INDOORS), (title.read(BUILDING), title.read(ROOM))) };
        let walked = std::mem::replace(&mut self.indoors, indoors) != indoors;
        let entered = std::mem::replace(&mut self.room, room) != room;
        let lightning = unsafe { title.read::<u32>(LIGHTNING) } != 0;
        let hurried = unsafe { title.read::<i32>(CLOCK_STEP_S) }.unsigned_abs() >= HURRIED_CLOCK_S;
        let lamp = unsafe { self.lamps_change(title, look) };
        if walked || entered || lightning || hurried {
            Change::Whole
        } else if lamp {
            Change::Lamp
        } else {
            Change::Nothing
        }
    }

    unsafe fn lamps_change(&mut self, title: Title, look: bool) -> bool {
        std::mem::swap(&mut self.before, &mut self.now);
        self.now.clear();
        let looked = std::mem::replace(&mut self.looked, look);
        let (lamps, count) = unsafe { (title.read::<usize>(LAMPS), title.read::<u32>(LAMPS_COUNT) as usize) };
        if !look || lamps == 0 {
            return false;
        }
        let camera: Place = unsafe { title.read(camera(title) + CAMERA_PLACE) };
        for lamp in (0..count.min(MOST_LAMPS)).map(|k| lamps + k * LAMP) {
            let place = unsafe { (lamp as *const Place).read_volatile() };
            let left_it = unsafe { ((lamp + LAMP_LEFT_IT) as *const u8).read_volatile() } != 0;
            let of_a_building = !left_it && unsafe { ((lamp + LAMP_FIXTURE) as *const usize).read_volatile() } != 0;
            if !of_a_building && within(place, camera, LOOKED_AT_M) {
                self.now.push((place, within(place, camera, NEAR_M)));
            }
        }
        looked && (one_is_new(&self.now, &self.before) || one_is_new(&self.before, &self.now))
    }
}
