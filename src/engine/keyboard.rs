use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::profile::{
    ButtonAction, ControllerProfile, MAX_MACRO_STEPS, MacroStep, RemappableButton,
};
use crate::protocol::{DPad, DualSenseButtons, RawInputState};

// OS key injection backend (`SendInput` on Windows, uinput on Linux, CoreGraphics on macOS).
// Key codes are Windows virtual-key codes on every platform so profiles stay portable.
#[cfg_attr(windows, path = "keyboard/sys_windows.rs")]
#[cfg_attr(target_os = "linux", path = "keyboard/sys_linux.rs")]
#[cfg_attr(target_os = "macos", path = "keyboard/sys_macos.rs")]
mod sys;
use self::sys::{send_combo_down, send_combo_up};
pub use self::sys::{poll_recorded_hotkey, send_combo_tap};

/// Plays a macro sequence asynchronously on a background thread so UI test clicks never block.
pub fn play_macro_test(steps: [MacroStep; MAX_MACRO_STEPS], len: u8) {
    let count = (len as usize).min(MAX_MACRO_STEPS);
    if count == 0 {
        return;
    }
    std::thread::spawn(move || {
        for (i, step) in steps.iter().take(count).enumerate() {
            if step.vk != 0 {
                send_combo_tap(step.vk, step.modifiers);
            }
            if i + 1 < count {
                std::thread::sleep(Duration::from_millis(step.delay_ms.max(15) as u64));
            }
        }
    });
}

/// Minimum continuous release duration before a new rising edge can trigger a hotkey.
/// Filters tactile switch contact bounce on both press and release (e.g. DualSense Edge Fn buttons)
/// without adding any latency to the initial press.
const MIN_RELEASE_DEBOUNCE: Duration = Duration::from_millis(40);
/// Minimum interval between consecutive non-hold hotkey triggers on the same button.
const MIN_TRIGGER_COOLDOWN: Duration = Duration::from_millis(60);

#[derive(Debug, Clone, Copy)]
struct QueuedMacroStep {
    vk: u16,
    modifiers: u8,
    due_at: Instant,
}

#[derive(Default)]
pub struct KeyboardInjector {
    prev_pressed: [bool; RemappableButton::SOURCES.len()],
    last_released_at: [Option<Instant>; RemappableButton::SOURCES.len()],
    last_triggered_at: [Option<Instant>; RemappableButton::SOURCES.len()],
    held_keys: [Option<(u16, u8)>; RemappableButton::SOURCES.len()],
    macro_queue: VecDeque<QueuedMacroStep>,
}

impl KeyboardInjector {
    #[inline]
    pub fn has_pending_macro(&self) -> bool {
        !self.macro_queue.is_empty()
    }

    pub fn update(&mut self, raw: &RawInputState, profile: &ControllerProfile, now: Instant) {
        let states = button_states(raw);

        for (idx, &src) in RemappableButton::SOURCES.iter().enumerate() {
            let pressed = states[idx];
            let was_pressed = self.prev_pressed[idx];
            self.prev_pressed[idx] = pressed;

            if !pressed && was_pressed {
                self.last_released_at[idx] = Some(now);
            }

            let action = if src == RemappableButton::MicMute
                && profile.mic_button_controls_windows_mic
            {
                ButtonAction::None
            } else {
                profile.action_map.get(src)
            };

            // If a previously held key is no longer bound to the same hold action, release it.
            if let Some((held_vk, held_mods)) = self.held_keys[idx] {
                let still_matching = pressed
                    && matches!(
                        action,
                        ButtonAction::Key {
                            vk,
                            modifiers,
                            hold: true
                        } if vk == held_vk && modifiers == held_mods
                    );
                if !still_matching {
                    send_combo_up(held_vk, held_mods);
                    self.held_keys[idx] = None;
                }
            }

            if pressed && !was_pressed && self.should_accept_trigger(idx, now) {
                self.last_triggered_at[idx] = Some(now);
                match action {
                    ButtonAction::None => {}
                    ButtonAction::Key {
                        vk,
                        modifiers,
                        hold,
                    } if vk != 0 => {
                        if hold {
                            send_combo_down(vk, modifiers);
                            self.held_keys[idx] = Some((vk, modifiers));
                        } else {
                            send_combo_tap(vk, modifiers);
                        }
                    }
                    ButtonAction::Key { .. } => {}
                    ButtonAction::Media(media) => {
                        send_combo_tap(media.vk(), 0);
                    }
                    ButtonAction::Macro { steps, len } => {
                        let count = (len as usize).min(MAX_MACRO_STEPS);
                        let mut cursor = now;
                        for step in steps.iter().take(count) {
                            if step.vk != 0 {
                                self.macro_queue.push_back(QueuedMacroStep {
                                    vk: step.vk,
                                    modifiers: step.modifiers,
                                    due_at: cursor,
                                });
                            }
                            cursor += Duration::from_millis(step.delay_ms.max(15) as u64);
                        }
                    }
                }
            }
        }

        self.tick(now);
    }

    pub fn tick(&mut self, now: Instant) {
        while let Some(front) = self.macro_queue.front().copied() {
            if front.due_at > now {
                break;
            }
            self.macro_queue.pop_front();
            send_combo_tap(front.vk, front.modifiers);
        }
    }

    #[inline]
    fn should_accept_trigger(&self, idx: usize, now: Instant) -> bool {
        if let Some(released_at) = self.last_released_at[idx] {
            if now.saturating_duration_since(released_at) < MIN_RELEASE_DEBOUNCE {
                return false;
            }
        }
        if let Some(triggered_at) = self.last_triggered_at[idx] {
            if now.saturating_duration_since(triggered_at) < MIN_TRIGGER_COOLDOWN {
                return false;
            }
        }
        true
    }

    pub fn release_all(&mut self) {
        for slot in &mut self.held_keys {
            if let Some((vk, mods)) = slot.take() {
                send_combo_up(vk, mods);
            }
        }
        self.macro_queue.clear();
        self.prev_pressed = [false; RemappableButton::SOURCES.len()];
        self.last_released_at = [None; RemappableButton::SOURCES.len()];
        self.last_triggered_at = [None; RemappableButton::SOURCES.len()];
    }
}

impl Drop for KeyboardInjector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn button_states(raw: &RawInputState) -> [bool; RemappableButton::SOURCES.len()] {
    let b = raw.buttons;
    let d_up = matches!(raw.dpad, DPad::North | DPad::NorthEast | DPad::NorthWest);
    let d_down = matches!(raw.dpad, DPad::South | DPad::SouthEast | DPad::SouthWest);
    let d_left = matches!(raw.dpad, DPad::West | DPad::NorthWest | DPad::SouthWest);
    let d_right = matches!(raw.dpad, DPad::East | DPad::NorthEast | DPad::SouthEast);
    [
        b.contains(DualSenseButtons::CROSS),
        b.contains(DualSenseButtons::CIRCLE),
        b.contains(DualSenseButtons::SQUARE),
        b.contains(DualSenseButtons::TRIANGLE),
        b.contains(DualSenseButtons::L1),
        b.contains(DualSenseButtons::R1),
        raw.l2_analog >= 32,
        raw.r2_analog >= 32,
        b.contains(DualSenseButtons::L3),
        b.contains(DualSenseButtons::R3),
        b.contains(DualSenseButtons::OPTIONS),
        b.contains(DualSenseButtons::CREATE),
        b.contains(DualSenseButtons::TOUCHPAD),
        b.contains(DualSenseButtons::MIC_MUTE),
        d_up,
        d_down,
        d_left,
        d_right,
        b.contains(DualSenseButtons::EDGE_FN1),
        b.contains(DualSenseButtons::EDGE_FN2),
        b.contains(DualSenseButtons::EDGE_PADDLE_L),
        b.contains(DualSenseButtons::EDGE_PADDLE_R),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::profile::{
        ActionMap, MOD_CTRL, MOD_SHIFT, MacroStep, MediaKey, format_key_combo,
    };

    #[test]
    fn key_combo_and_media_formatting() {
        assert_eq!(format_key_combo(0x4D, MOD_CTRL | MOD_SHIFT), "Ctrl+Shift+M");
        assert_eq!(format_key_combo(0x7C, 0), "F13");
        assert_eq!(
            ButtonAction::Media(MediaKey::PlayPause).format_label(),
            "Play/Pause"
        );
        assert_eq!(
            ButtonAction::Key {
                vk: 0x4D,
                modifiers: MOD_CTRL | MOD_SHIFT,
                hold: true
            }
            .format_label(),
            "Ctrl+Shift+M (Hold)"
        );
    }

    #[test]
    fn action_map_toml_skips_unbound_buttons() {
        let mut map = ActionMap::default();
        map.set(
            RemappableButton::MicMute,
            ButtonAction::Key {
                vk: 0x4D,
                modifiers: MOD_CTRL | MOD_SHIFT,
                hold: false,
            },
        );
        let mut steps = [MacroStep::default(); MAX_MACRO_STEPS];
        steps[0] = MacroStep {
            vk: 0x45,
            modifiers: 0,
            delay_ms: 50,
        };
        steps[1] = MacroStep {
            vk: 0x20,
            modifiers: 0,
            delay_ms: 50,
        };
        map.set(
            RemappableButton::Create,
            ButtonAction::Macro { steps, len: 2 },
        );
        assert_eq!(map.custom_count(), 2);

        let raw = toml::to_string_pretty(&map).unwrap();
        assert!(raw.contains("mic_mute"));
        assert!(raw.contains("create"));
        assert!(!raw.contains("cross"));

        let parsed: ActionMap = toml::from_str(&raw).unwrap();
        assert_eq!(parsed, map);
    }

    #[test]
    fn edge_buttons_map_in_keyboard_states_and_action_map() {
        let raw = RawInputState {
            buttons: DualSenseButtons::EDGE_FN1 | DualSenseButtons::EDGE_PADDLE_R,
            ..Default::default()
        };
        let states = button_states(&raw);
        let idx = |b: RemappableButton| {
            RemappableButton::SOURCES
                .iter()
                .position(|&s| s == b)
                .unwrap()
        };
        assert!(states[idx(RemappableButton::EdgeFn1)]);
        assert!(!states[idx(RemappableButton::EdgeFn2)]);
        assert!(!states[idx(RemappableButton::EdgePaddleL)]);
        assert!(states[idx(RemappableButton::EdgePaddleR)]);

        let mut map = ActionMap::default();
        map.set(
            RemappableButton::EdgePaddleL,
            ButtonAction::Media(MediaKey::PlayPause),
        );
        let serialized = toml::to_string_pretty(&map).unwrap();
        assert!(serialized.contains("edge_paddle_l"));
        let parsed: ActionMap = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed, map);
    }

    #[test]
    fn hotkey_debounce_rejects_press_and_release_bounce() {
        let mut inj = KeyboardInjector::default();
        let t0 = Instant::now();
        let idx = 18; // EdgeFn1

        // Initial press fires immediately with zero latency.
        assert!(inj.should_accept_trigger(idx, t0));
        inj.last_triggered_at[idx] = Some(t0);

        // Press bounce 8ms later (after brief 4ms dropout) is suppressed.
        inj.last_released_at[idx] = Some(t0 + Duration::from_millis(4));
        assert!(!inj.should_accept_trigger(idx, t0 + Duration::from_millis(8)));

        // Release bounce after holding for 200ms (4ms after release) is suppressed.
        let t_rel = t0 + Duration::from_millis(200);
        inj.last_released_at[idx] = Some(t_rel);
        assert!(!inj.should_accept_trigger(idx, t_rel + Duration::from_millis(4)));

        // Genuine next press after 50ms release gap is accepted.
        assert!(inj.should_accept_trigger(idx, t_rel + Duration::from_millis(50)));
    }
}
