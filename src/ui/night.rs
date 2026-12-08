use std::f64::consts::TAU;

use crate::config::Config;
use crate::ui::widgets::{D2DCanvas, TextAlign, TextStyle, TextWeight};
use crate::ui::{RectF, RenderState};

/// Night mode start hour (inclusive, 22:00 local time).
pub const NIGHT_START_HOUR: u8 = 22;

/// Night mode end hour (exclusive, 07:00 local time).
pub const NIGHT_END_HOUR: u8 = 7;

/// Interval between OLED anti-burn-in pixel shifts (10 minutes = 600 s).
pub const OLED_SHIFT_INTERVAL_SECS: f64 = 600.0;

/// Nine micro-offset points (±2 px) cycled once every 10 minutes to prevent OLED burn-in.
pub const OLED_SHIFT_OFFSETS: [(i32, i32); 9] = [
    (0, 0),
    (2, 0),
    (2, 2),
    (0, 2),
    (-2, 2),
    (-2, 0),
    (-2, -2),
    (0, -2),
    (2, -2),
];

/// Period of the danger breathing pulse (1.2 s -> 0.83 Hz, well below WCAG 2.3.1's 3 Hz limit).
pub const DANGER_PULSE_PERIOD_SECS: f64 = 1.2;

/// Total active duration of the danger pulse before switching to static silent coloring (10 s).
pub const DANGER_PULSE_DURATION_SECS: f64 = 10.0;

/// Minimum opacity during the danger sine pulse.
pub const DANGER_PULSE_MIN_ALPHA: f32 = 0.55;

/// Maximum opacity during the danger sine pulse.
pub const DANGER_PULSE_MAX_ALPHA: f32 = 1.0;

/// Subtle top-right indicator rendered while Overlay click-through is temporarily disabled.
pub const INTERACT_BADGE_TEXT: &str = "INTERACT · ESC";

/// Stateful ambient display controller managing:
/// - Automatic night low-brightness window detection (`22:00 <= t || t < 07:00`)
/// - OLED ±2 px pixel-shift cycle (every 10 minutes across 9 offsets)
/// - Danger breathing pulse state machine (`1.2 s` sine `1.0 <-> 0.55` for `10 s`, then static)
/// - Overlay interactive-mode countdown with pointer activity renewal
#[derive(Clone, Debug, Default)]
pub struct AmbientController {
    oled_epoch_qpc: f64,
    danger_started_qpc: Option<f64>,
    interact_active: bool,
    interact_last_activity_qpc: Option<f64>,
}

impl AmbientController {
    /// Creates a new [`AmbientController`] with all transient timers idle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Optionally anchors the OLED pixel-shift cycle phase to a specific QPC start timestamp
    /// (defaults to `0.0`).
    pub fn set_oled_epoch(&mut self, now_qpc: f64) {
        if now_qpc.is_finite() {
            self.oled_epoch_qpc = now_qpc;
        }
    }

    /// Resets transient state machines (danger pulse and interact session), e.g., on power resume.
    pub fn reset(&mut self) {
        self.danger_started_qpc = None;
        self.interact_active = false;
        self.interact_last_activity_qpc = None;
    }

    /// Returns `true` when `hour` falls inside the night window (`22:00 <= t || t < 07:00`).
    ///
    /// Invalid hours (`>= 24`) return `false`.
    pub fn is_night_window(hour: u8) -> bool {
        hour < NIGHT_END_HOUR || (NIGHT_START_HOUR..24).contains(&hour)
    }

    /// Convenience helper checking both configuration flag and local hour.
    pub fn is_night_active(enabled: bool, hour: u8) -> bool {
        enabled && Self::is_night_window(hour)
    }

    /// Returns the current OLED anti-burn-in pixel offset `(dx, dy)` in `{-2, 0, +2}`.
    ///
    /// Cycles through [`OLED_SHIFT_OFFSETS`] once every 10 minutes (`600 s`) when `enabled` is
    /// `true`; returns `(0, 0)` when disabled or given a non-finite timestamp.
    pub fn oled_offset(&self, enabled: bool, now_qpc: f64) -> (i32, i32) {
        if !enabled || !now_qpc.is_finite() {
            return (0, 0);
        }
        let elapsed = (now_qpc - self.oled_epoch_qpc).max(0.0);
        let step = (elapsed / OLED_SHIFT_INTERVAL_SECS).floor() as u64;
        let idx = (step % (OLED_SHIFT_OFFSETS.len() as u64)) as usize;
        OLED_SHIFT_OFFSETS[idx]
    }

    /// Danger breathing pulse state machine:
    /// - When `any_danger` is `false`, clears the pulse timer and returns `None`.
    /// - Upon entering `any_danger == true`, emits a `1.2 s` period sinusoidal opacity
    ///   in `0.55..=1.0` (`Some(alpha)`) for `10 s`.
    /// - After `> 10 s` of continuous danger, returns `None` to transition to silent static
    ///   coloring until danger clears and recurs.
    pub fn danger_pulse_alpha(&mut self, any_danger: bool, now_qpc: f64) -> Option<f32> {
        if !any_danger {
            self.danger_started_qpc = None;
            return None;
        }
        if !now_qpc.is_finite() {
            return None;
        }

        let started = match self.danger_started_qpc {
            Some(t) if now_qpc >= t => t,
            _ => {
                self.danger_started_qpc = Some(now_qpc);
                now_qpc
            }
        };

        let elapsed = now_qpc - started;
        if elapsed > DANGER_PULSE_DURATION_SECS {
            return None;
        }

        // Phase-shifted sine wave: cos(2*pi*t/T) starts at 1.0 (t=0), dips to 0.55 (t=0.6s),
        // and returns to 1.0 (t=1.2s).
        let phase = TAU * (elapsed / DANGER_PULSE_PERIOD_SECS);
        let wave = 0.5 * (1.0 + phase.cos());
        let alpha = DANGER_PULSE_MIN_ALPHA
            + (DANGER_PULSE_MAX_ALPHA - DANGER_PULSE_MIN_ALPHA) * (wave as f32);
        Some(alpha.clamp(DANGER_PULSE_MIN_ALPHA, DANGER_PULSE_MAX_ALPHA))
    }

    /// Enters Overlay interactive mode (click-through disabled) and records the start timestamp.
    pub fn enter_interact(&mut self, now_qpc: f64) {
        self.interact_active = true;
        self.interact_last_activity_qpc = now_qpc.is_finite().then_some(now_qpc);
    }

    /// Renews the Overlay interactive-mode countdown on mouse movement or click.
    ///
    /// Has no effect if interactive mode is not currently active.
    pub fn touch_interact(&mut self, now_qpc: f64) {
        if self.interact_active && now_qpc.is_finite() {
            self.interact_last_activity_qpc = Some(now_qpc);
        }
    }

    /// Explicitly exits Overlay interactive mode (e.g., on `Esc` or hotkey toggle).
    pub fn exit_interact(&mut self) {
        self.interact_active = false;
        self.interact_last_activity_qpc = None;
    }

    /// Checks whether Overlay interactive mode is still active at `now_qpc`.
    ///
    /// - If `timeout_secs > 0` and idle duration has reached `timeout_secs`, automatically exits
    ///   interactive mode and returns `false` so the caller can restore click-through.
    /// - If `timeout_secs == 0`, never auto-expires (remains `true` until [`Self::exit_interact`]).
    pub fn check_interact_active(&mut self, timeout_secs: u64, now_qpc: f64) -> bool {
        if !self.interact_active {
            return false;
        }
        if timeout_secs == 0 {
            return true;
        }
        if !now_qpc.is_finite() {
            return true;
        }

        match self.interact_last_activity_qpc {
            Some(last) => {
                if now_qpc < last {
                    self.interact_last_activity_qpc = Some(now_qpc);
                    return true;
                }
                if (now_qpc - last) >= (timeout_secs as f64) {
                    self.exit_interact();
                    false
                } else {
                    true
                }
            }
            None => {
                self.interact_last_activity_qpc = Some(now_qpc);
                true
            }
        }
    }

    /// Returns whether Overlay interactive mode is currently active without evaluating timeout.
    pub fn is_interact_active(&self) -> bool {
        self.interact_active
    }

    /// Synchronizes ambient fields of `state` (`night_active`, `oled_offset`, `danger_pulse_alpha`,
    /// `interact_active`) from `config`, current local hour, danger presence, and monotonic clock.
    ///
    /// Returns `true` if `interact_active` expired during this update (meaning the window layer
    /// should restore `WS_EX_TRANSPARENT` click-through).
    pub fn update_render_state(
        &mut self,
        state: &mut RenderState,
        config: &Config,
        local_hour: u8,
        any_danger: bool,
        now_qpc: f64,
    ) -> bool {
        let was_interact = self.interact_active;
        let interact_now = self.check_interact_active(config.window.interact_timeout_secs, now_qpc);
        let expired = was_interact && !interact_now;

        state.night_active = Self::is_night_active(config.theme.night_mode, local_hour);
        state.oled_offset = self.oled_offset(config.theme.oled_shift, now_qpc);
        state.danger_pulse_alpha = self.danger_pulse_alpha(any_danger, now_qpc);
        state.interact_active = interact_now;

        expired
    }
}

/// Draws the Overlay interactive-mode indicator per `T15` visual specification:
/// - Top 1 px hairline in bright `theme.accent` (`#22D3EE`)
/// - Subtle top-right `INTERACT · ESC` label (10 px, `theme.accent`)
///
/// No-op when `state.interact_active == false`.
pub fn draw_interact_indicator(canvas: &mut D2DCanvas<'_>, logical_w: f32, state: &RenderState) {
    if !state.interact_active || !logical_w.is_finite() || logical_w <= 0.0 {
        return;
    }

    canvas.draw_hline(0.0, logical_w, 0.0, canvas.theme.accent);
    canvas.draw_text(
        INTERACT_BADGE_TEXT,
        RectF::new((logical_w - 160.0).max(0.0), 3.0, 136.0, 14.0),
        TextStyle::mono(10.0, TextWeight::Medium)
            .with_align(TextAlign::Right)
            .with_letter_spacing(0.08)
            .with_ellipsis(false),
        canvas.theme.accent,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_window_boundaries() {
        // 21:59 -> hour 21 (day)
        assert!(!AmbientController::is_night_window(21));
        // 22:00 -> hour 22 (night begins)
        assert!(AmbientController::is_night_window(22));
        // Late night / midnight / early morning
        assert!(AmbientController::is_night_window(23));
        assert!(AmbientController::is_night_window(0));
        assert!(AmbientController::is_night_window(3));
        // 06:59 -> hour 6 (night continues)
        assert!(AmbientController::is_night_window(6));
        // 07:00 -> hour 7 (day resumes)
        assert!(!AmbientController::is_night_window(7));
        assert!(!AmbientController::is_night_window(12));
        assert!(!AmbientController::is_night_window(14));
        // Out-of-range hour guard
        assert!(!AmbientController::is_night_window(24));
        assert!(!AmbientController::is_night_window(255));

        // Config flag gating
        assert!(!AmbientController::is_night_active(false, 23));
        assert!(AmbientController::is_night_active(true, 23));
        assert!(!AmbientController::is_night_active(true, 14));
    }

    #[test]
    fn oled_offset_cycles_every_ten_minutes_and_respects_enabled_flag() {
        let ctrl = AmbientController::new();

        // Disabled always returns (0, 0) regardless of elapsed time.
        for step in 0..12 {
            assert_eq!(
                ctrl.oled_offset(false, step as f64 * OLED_SHIFT_INTERVAL_SECS),
                (0, 0)
            );
        }

        // Enabled cycles through all 9 offset points every 600 s and wraps at 5400 s.
        for (i, &expected) in OLED_SHIFT_OFFSETS.iter().enumerate() {
            let t_start = i as f64 * OLED_SHIFT_INTERVAL_SECS;
            let t_mid = t_start + 300.0;
            let t_end = t_start + 599.9;
            assert_eq!(ctrl.oled_offset(true, t_start), expected);
            assert_eq!(ctrl.oled_offset(true, t_mid), expected);
            assert_eq!(ctrl.oled_offset(true, t_end), expected);
        }

        // Full 90-minute wrap back to index 0 and index 1.
        assert_eq!(
            ctrl.oled_offset(true, 9.0 * OLED_SHIFT_INTERVAL_SECS),
            (0, 0)
        );
        assert_eq!(
            ctrl.oled_offset(true, 10.0 * OLED_SHIFT_INTERVAL_SECS),
            (2, 0)
        );

        // Non-finite timestamp guard.
        assert_eq!(ctrl.oled_offset(true, f64::NAN), (0, 0));
        assert_eq!(ctrl.oled_offset(true, f64::INFINITY), (0, 0));
    }

    #[test]
    fn oled_offset_supports_custom_epoch() {
        let mut ctrl = AmbientController::new();
        ctrl.set_oled_epoch(1000.0);
        assert_eq!(ctrl.oled_offset(true, 1000.0), (0, 0));
        assert_eq!(ctrl.oled_offset(true, 1599.0), (0, 0));
        assert_eq!(ctrl.oled_offset(true, 1600.0), (2, 0));
    }

    #[test]
    fn danger_pulse_oscillates_for_ten_seconds_then_silences() {
        let mut ctrl = AmbientController::new();

        // No danger -> None.
        assert_eq!(ctrl.danger_pulse_alpha(false, 10.0), None);

        // Enter danger at t = 100.0 -> starts at peak alpha 1.0.
        let a0 = ctrl
            .danger_pulse_alpha(true, 100.0)
            .expect("pulse active at t=0");
        assert!((a0 - 1.0).abs() < 1e-4, "expected ~1.0 at t=0, got {a0}");

        // Half-period (0.6 s) -> trough alpha 0.55.
        let a_half = ctrl
            .danger_pulse_alpha(true, 100.6)
            .expect("pulse active at t=0.6s");
        assert!(
            (a_half - 0.55).abs() < 1e-4,
            "expected ~0.55 at half period, got {a_half}"
        );

        // Full period (1.2 s) -> back to peak 1.0.
        let a_full = ctrl
            .danger_pulse_alpha(true, 101.2)
            .expect("pulse active at t=1.2s");
        assert!(
            (a_full - 1.0).abs() < 1e-4,
            "expected ~1.0 at full period, got {a_full}"
        );

        // Sample densely across 0..=10.0 s: every value must be Some(0.55..=1.0).
        for step in 0..=100 {
            let t = 100.0 + (step as f64) * 0.1;
            let alpha = ctrl
                .danger_pulse_alpha(true, t)
                .unwrap_or_else(|| panic!("expected Some during 0..=10s at elapsed={}", t - 100.0));
            assert!(
                (DANGER_PULSE_MIN_ALPHA..=DANGER_PULSE_MAX_ALPHA).contains(&alpha),
                "alpha {alpha} out of [0.55, 1.0] at t={t}"
            );
        }

        // Strictly > 10 s -> None (silent static coloring).
        assert_eq!(ctrl.danger_pulse_alpha(true, 110.01), None);
        assert_eq!(ctrl.danger_pulse_alpha(true, 125.0), None);

        // Clearing danger and re-entering starts a fresh 10 s pulse window.
        assert_eq!(ctrl.danger_pulse_alpha(false, 126.0), None);
        let a_reenter = ctrl
            .danger_pulse_alpha(true, 130.0)
            .expect("pulse restarts after danger clears");
        assert!((a_reenter - 1.0).abs() < 1e-4);
    }

    #[test]
    fn interact_mode_auto_expires_and_renews_on_touch() {
        let mut ctrl = AmbientController::new();

        // Initially inactive; touching while inactive must not activate it.
        assert!(!ctrl.check_interact_active(10, 50.0));
        ctrl.touch_interact(51.0);
        assert!(!ctrl.check_interact_active(10, 52.0));

        // Enter interact at t = 100.0 with 10 s timeout.
        ctrl.enter_interact(100.0);
        assert!(ctrl.check_interact_active(10, 100.0));
        assert!(ctrl.check_interact_active(10, 109.9));

        // Renew at t = 108.0 -> extends expiry to t = 118.0.
        ctrl.touch_interact(108.0);
        assert!(ctrl.check_interact_active(10, 110.5));
        assert!(ctrl.check_interact_active(10, 117.9));

        // Reaches 10 s since last touch -> auto-exits and stays false.
        assert!(!ctrl.check_interact_active(10, 118.0));
        assert!(!ctrl.is_interact_active());
        assert!(!ctrl.check_interact_active(10, 118.5));

        // Manual exit immediately ends interact mode.
        ctrl.enter_interact(200.0);
        assert!(ctrl.check_interact_active(10, 201.0));
        ctrl.exit_interact();
        assert!(!ctrl.check_interact_active(10, 201.5));

        // timeout_secs == 0 disables auto-expiry.
        ctrl.enter_interact(300.0);
        assert!(ctrl.check_interact_active(0, 10_000.0));
        ctrl.exit_interact();
        assert!(!ctrl.check_interact_active(0, 10_001.0));
    }

    #[test]
    fn update_render_state_integrates_all_ambient_controls() {
        let mut ctrl = AmbientController::new();
        let mut cfg = Config::default();
        cfg.theme.night_mode = true;
        cfg.theme.oled_shift = true;
        cfg.window.interact_timeout_secs = 10;

        let mut state = RenderState::default();
        ctrl.enter_interact(600.0);

        // At t = 600.0, hour = 23, danger = true: night on, oled step 1 = (2, 0), pulse active, interact active.
        let expired = ctrl.update_render_state(&mut state, &cfg, 23, true, 600.0);
        assert!(!expired);
        assert!(state.night_active);
        assert_eq!(state.oled_offset, (2, 0));
        assert!(state.danger_pulse_alpha.is_some());
        assert!(state.interact_active);

        // At t = 610.5 (> 10 s interact & > 10 s danger), hour = 7 (day): interact expires, pulse silences, night off.
        let expired = ctrl.update_render_state(&mut state, &cfg, 7, true, 610.5);
        assert!(expired);
        assert!(!state.night_active);
        assert_eq!(state.oled_offset, (2, 0));
        assert_eq!(state.danger_pulse_alpha, None);
        assert!(!state.interact_active);
    }
}
