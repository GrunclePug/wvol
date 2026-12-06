use smithay_client_toolkit::seat::pointer::AxisScroll;

/// How close to 100% a value snaps to it.
pub const SNAP: i32 = 4;

/// A standard wheel notch in `wl_pointer.axis` surface-pixel units.
pub const AXIS_NOTCH: f64 = 15.0;

/// High-resolution wheel scroll units per logical detent (`wl_pointer.axis_value120`).
const VALUE120_NOTCH: i32 = 120;

/// Slider state: volume in percent and mute flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// Highest allowed volume in percent (100 to 300).
    pub max: i32,
    /// Percent a scroll notch or key press changes the volume by.
    pub step: i32,
    pub value: i32,
    pub muted: bool,
    /// True when the sink started above `max` and has not yet been written down
    /// to `max`, so an explicit selection of `max` still emits an update.
    pub above_max: bool,
}

impl Model {
    /// Keeps `v` within `0..=self.max`, snapping values within [`SNAP`] of 100%
    /// when boost is enabled (`max > 100`), while always letting the upper
    /// endpoint reach `self.max` (even when `max` is `101..=104`).
    pub fn clamp(&self, v: i32) -> i32 {
        let v = v.clamp(0, self.max);
        if self.max > 100 && v < self.max && (100 - SNAP..=100 + SNAP).contains(&v) {
            return 100;
        }
        v
    }

    /// Sets the volume (applying 100% snap), unmuting, and reports whether
    /// anything changed.
    pub fn set(&mut self, v: i32) -> bool {
        self.apply_value(self.clamp(v))
    }

    /// Changes the volume by `steps` increments of `self.step`, unmuting.
    ///
    /// Snapping to 100% is direction-aware: moving toward 100% into the snap
    /// zone lands on 100%, while stepping away from 100% never snaps back
    /// even when `self.step <= SNAP`.
    pub fn nudge(&mut self, steps: i32) -> bool {
        let raw = self
            .value
            .saturating_add(steps.saturating_mul(self.step))
            .clamp(0, self.max);
        let approaching_100 = (steps > 0 && self.value < 100) || (steps < 0 && self.value > 100);
        let target = if approaching_100
            && self.max > 100
            && raw < self.max
            && (100 - SNAP..=100 + SNAP).contains(&raw)
        {
            100
        } else {
            raw
        };
        self.apply_value(target)
    }

    fn apply_value(&mut self, target: i32) -> bool {
        if target == self.value && !self.muted && !self.above_max {
            return false;
        }
        self.value = target;
        self.muted = false;
        self.above_max = false;
        true
    }

    /// Toggles the muted state.
    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
    }

    /// Reports whether the volume is above 100%.
    pub fn is_boosted(&self) -> bool {
        self.value > 100
    }
}

/// Accumulates vertical scroll events into discrete volume steps.
///
/// Negative scroll deltas (scrolling up) produce positive steps (volume up);
/// positive scroll deltas (scrolling down) produce negative steps (volume down).
#[derive(Debug, Default, Clone, Copy)]
pub struct ScrollAccumulator {
    /// Residual continuous scroll in `wl_pointer.axis` surface-pixel units.
    axis: f64,
    /// Residual high-resolution scroll in `wl_pointer.axis_value120` units.
    value120: i32,
}

impl ScrollAccumulator {
    /// Consumes a vertical `AxisScroll` frame and returns the number of volume
    /// steps to nudge (positive = volume up, negative = volume down).
    pub fn push(&mut self, scroll: AxisScroll) -> i32 {
        let steps = if scroll.value120 != 0 {
            self.axis = 0.0;
            self.value120 = self.value120.saturating_add(scroll.value120);
            // Divide before negating so `i32::MIN` never overflows.
            let s = -(self.value120 / VALUE120_NOTCH);
            self.value120 = self
                .value120
                .saturating_add(s.saturating_mul(VALUE120_NOTCH));
            s
        } else if scroll.discrete != 0 {
            self.axis = 0.0;
            self.value120 = 0;
            scroll.discrete.saturating_neg()
        } else if scroll.absolute != 0.0 && scroll.absolute.is_finite() {
            self.value120 = 0;
            self.axis += scroll.absolute;
            let raw = (-self.axis / AXIS_NOTCH).trunc();
            let clamped = raw.clamp(-10_000.0, 10_000.0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "truncated f64 is clamped to [-10_000.0, 10_000.0]"
            )]
            let s = clamped as i32;
            if s != 0 {
                self.axis += f64::from(s) * AXIS_NOTCH;
            }
            s
        } else {
            0
        };

        if scroll.stop {
            self.axis = 0.0;
            self.value120 = 0;
        }

        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_snap() {
        let m = Model {
            max: 150,
            step: 5,
            value: 50,
            muted: false,
            above_max: false,
        };
        let cases = [
            (-10, 0),
            (0, 0),
            (95, 95),
            (96, 100),
            (100, 100),
            (104, 100),
            (105, 105),
            (160, 150),
        ];
        for (input, want) in cases {
            assert_eq!(m.clamp(input), want, "clamp({input})");
        }

        // Without room above 100, there is nothing to snap to.
        let no_boost = Model {
            max: 100,
            step: 5,
            value: 50,
            muted: false,
            above_max: false,
        };
        assert_eq!(no_boost.clamp(97), 97);

        // Low boost ceilings (101..=104) must remain reachable at the upper end.
        for max in 101..=104 {
            let low_boost = Model {
                max,
                step: 1,
                value: 100,
                muted: false,
                above_max: false,
            };
            assert_eq!(low_boost.clamp(max), max, "max={max} must be reachable");
            assert_eq!(low_boost.clamp(max + 10), max);
            assert_eq!(low_boost.clamp(98), 100);
        }
    }

    #[test]
    fn nudge_across_snap_and_bounds() {
        // 97 is in the snap zone, so stepping from 92 lands on 100.
        let mut m = Model {
            max: 150,
            step: 5,
            value: 92,
            muted: false,
            above_max: false,
        };
        for want in [100, 105, 110] {
            assert!(m.nudge(1));
            assert_eq!(m.value, want);
        }

        m.value = 148;
        assert!(m.nudge(1));
        assert_eq!(m.value, 150);
        assert!(!m.nudge(1), "nudge at max should report no change");

        m.muted = true;
        assert!(
            m.set(150),
            "setting the same volume while muted must unmute and report a change"
        );
        assert!(!m.muted);

        // When the sink started above --max, selecting max explicitly reports a
        // change once so the sink gets clamped down to max.
        let mut above = Model {
            max: 150,
            step: 5,
            value: 150,
            muted: false,
            above_max: true,
        };
        assert!(above.set(150));
        assert!(!above.above_max);
        assert!(!above.set(150));
    }

    #[test]
    fn nudge_with_small_steps_never_traps_at_100() {
        for step in 1..=4 {
            let mut m = Model {
                max: 150,
                step,
                value: 100,
                muted: false,
                above_max: false,
            };
            assert!(m.nudge(1), "step={step}: nudge(1) from 100 must advance");
            assert_eq!(m.value, 100 + step);
            assert!(
                m.nudge(1),
                "step={step}: second nudge(1) must not snap back"
            );
            assert_eq!(m.value, 100 + 2 * step);

            m.value = 100;
            assert!(m.nudge(-1), "step={step}: nudge(-1) from 100 must decrease");
            assert_eq!(m.value, 100 - step);
            assert!(
                m.nudge(-1),
                "step={step}: second nudge(-1) must not snap back"
            );
            assert_eq!(m.value, 100 - 2 * step);

            // Approaching 100 into the snap zone still snaps cleanly.
            m.value = 100 - SNAP - step;
            assert!(m.nudge(1));
            assert_eq!(m.value, 100, "step={step}: approaching from below snaps");

            m.value = 100 + SNAP + step;
            assert!(m.nudge(-1));
            assert_eq!(m.value, 100, "step={step}: approaching from above snaps");
        }
    }

    #[test]
    fn scroll_fractional_negative_and_positive_are_symmetric() {
        // Regression test for issue #1: small negative touchpad scroll-up deltas
        // (such as -0.25 or -0.4) must accumulate without precision loss,
        // symmetrically with positive scroll-down deltas.
        for &(delta, count_for_one_step) in &[(0.25_f64, 60_usize), (0.4_f64, 38_usize)] {
            let mut up = ScrollAccumulator::default();
            let mut down = ScrollAccumulator::default();

            let mut up_total = 0;
            let mut down_total = 0;
            for i in 0..count_for_one_step {
                let s_up = up.push(AxisScroll {
                    absolute: -delta,
                    ..Default::default()
                });
                let s_down = down.push(AxisScroll {
                    absolute: delta,
                    ..Default::default()
                });
                assert_eq!(
                    s_up, -s_down,
                    "asymmetry at delta={delta} iteration {i}: up={s_up}, down={s_down}"
                );
                up_total += s_up;
                down_total += s_down;
            }
            assert_eq!(up_total, 1, "delta=-{delta} x {count_for_one_step}");
            assert_eq!(down_total, -1, "delta=+{delta} x {count_for_one_step}");
        }
    }

    #[test]
    fn scroll_fractional_wl_fixed_resolution() {
        // Smallest negative wl_fixed step (-1/256): 15 * 256 = 3840 events = 1 step up.
        let step_unit = -1.0 / 256.0;
        let mut acc = ScrollAccumulator::default();
        let mut total = 0;
        for _ in 0..(15 * 256) {
            total += acc.push(AxisScroll {
                absolute: step_unit,
                ..Default::default()
            });
        }
        assert_eq!(total, 1);
    }

    #[test]
    fn scroll_value120_and_discrete_do_not_double_count() {
        let mut acc = ScrollAccumulator::default();

        // Standard mouse wheel frame sends both absolute and value120.
        let s = acc.push(AxisScroll {
            absolute: -15.0,
            value120: -120,
            discrete: -1,
            ..Default::default()
        });
        assert_eq!(s, 1);

        // High-res wheel: 4 micro-steps of -30 = 1 logical detent.
        let mut total = 0;
        for _ in 0..4 {
            total += acc.push(AxisScroll {
                absolute: -3.75,
                value120: -30,
                ..Default::default()
            });
        }
        assert_eq!(total, 1);

        // Legacy discrete without value120.
        let s = acc.push(AxisScroll {
            absolute: 15.0,
            discrete: 1,
            ..Default::default()
        });
        assert_eq!(s, -1);

        // Extreme i32::MIN value120 must not overflow on negation.
        let mut extreme = ScrollAccumulator::default();
        assert_eq!(
            extreme.push(AxisScroll {
                value120: i32::MIN,
                ..Default::default()
            }),
            -(i32::MIN / VALUE120_NOTCH)
        );
    }

    #[test]
    fn scroll_stop_clears_residual() {
        let mut acc = ScrollAccumulator::default();
        assert_eq!(
            acc.push(AxisScroll {
                absolute: -14.0,
                ..Default::default()
            }),
            0
        );
        assert_eq!(
            acc.push(AxisScroll {
                stop: true,
                ..Default::default()
            }),
            0
        );
        // After stop, a small -2.0 should not trigger a step from stale residual.
        assert_eq!(
            acc.push(AxisScroll {
                absolute: -2.0,
                ..Default::default()
            }),
            0
        );
    }
}
