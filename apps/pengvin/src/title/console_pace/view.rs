// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

use super::light::camera;
use super::title::Title;

const STANCE: usize = 0xC0;
const LENS: usize = 0x6D0;

const MOST_UNSEEN: f32 = 0.0025;
const A_JUMP: f32 = 0.25;
const SETTLES_IN: u32 = 16;
const NEAR_M: f32 = 5.0;
const FAR_M: f32 = 5000.0;
const BORDER: [[f32; 2]; 8] = [[-1.0, 0.0], [1.0, 0.0], [0.0, -1.0], [0.0, 1.0], [-1.0, -1.0], [-1.0, 1.0], [1.0, -1.0], [1.0, 1.0]];
const UNIT: std::ops::Range<f32> = 0.98..1.02;
const HALF_HEIGHTS: std::ops::Range<f32> = 0.01..100.0;
const ASPECTS: std::ops::Range<f32> = 0.1..10.0;

type Axis = [f32; 3];

fn dot(a: Axis, b: Axis) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

#[derive(Clone, Copy)]
struct Eye {
    axes: [Axis; 3],
    place: Axis,
    half: [f32; 2],
}

impl Eye {
    unsafe fn of(title: Title) -> Option<Eye> {
        let camera = unsafe { camera(title) };
        let [right, up, back, place] = unsafe { title.read::<[[f32; 4]; 4]>(camera + STANCE) }.map(|[x, y, z, _]| [x, y, z]);
        let [_, _, fov_degrees, aspect] = unsafe { title.read::<[f32; 4]>(camera + LENS) };
        let axes = [right, up, back];
        let high = (0.5 * fov_degrees).to_radians().tan();
        let stands = axes.into_iter().all(|axis| UNIT.contains(&dot(axis, axis))) && place.into_iter().all(f32::is_finite);
        let sees = HALF_HEIGHTS.contains(&high) && ASPECTS.contains(&aspect);
        (stands && sees).then_some(Eye { axes, place, half: [high * aspect, high] })
    }

    fn unseen_by(&self, other: &Eye, far_m: f32) -> f32 {
        let unseen = |[x, y]: [f32; 2]| {
            let from_it: Axis = std::array::from_fn(|n| {
                let ray = x * self.half[0] * self.axes[0][n] + y * self.half[1] * self.axes[1][n] - self.axes[2][n];
                far_m * ray + self.place[n] - other.place[n]
            });
            let [across, above, behind] = other.axes.map(|axis| dot(axis, from_it));
            let edge = (across.abs() / other.half[0]).max(above.abs() / other.half[1]);
            if behind < 0.0 { (0.5 * (edge / -behind - 1.0)).clamp(0.0, 1.0) } else { 1.0 }
        };
        BORDER.into_iter().map(unseen).fold(0.0, f32::max)
    }
}

pub(super) struct View {
    before: Option<Eye>,
    settles_in: u32,
    lands_in: u32,
}

impl View {
    pub(super) const fn new() -> View {
        View { before: None, settles_in: 0, lands_in: 0 }
    }

    pub(super) unsafe fn turns(&mut self, title: Title) {
        let now = unsafe { Eye::of(title) };
        let before = std::mem::replace(&mut self.before, now);
        let unseen = now.zip(before).map_or(1.0, |(now, before)| {
            let [near, far] = [NEAR_M, FAR_M].map(|far_m| now.unseen_by(&before, far_m));
            near.max(far).max(before.unseen_by(&now, FAR_M))
        });
        for (left, most) in [(&mut self.settles_in, MOST_UNSEEN), (&mut self.lands_in, A_JUMP)] {
            *left = if unseen > most { SETTLES_IN } else { left.saturating_sub(1) };
        }
    }

    pub(super) fn settles(&self) -> bool {
        self.settles_in > 0
    }

    pub(super) fn jumps(&self) -> bool {
        self.lands_in > 0
    }
}
