//! A local face backed by the recorder's single audio state machine.
use super::{Target, TouchAct, UiState, Update};
use crate::control::{Button, Control, Edge};
use crate::ui::layout::Rect;

pub const ACTION: Rect = Rect::new(56, 262, 368, 84);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Recording {
    Idle, Opening, Active, Saving, Saved, Interrupted, NeedsApp, Busy,
    /// The host had no disk space for it (`REC_NO_SPACE`).
    DiskFull,
    /// This board has no microphone (the LilyGo dev board).
    NoMic,
}

impl Recording {
    pub const ALL: [Recording; 10] = [
        Recording::Idle, Recording::Opening, Recording::Active, Recording::Saving,
        Recording::Saved, Recording::Interrupted, Recording::NeedsApp, Recording::Busy,
        Recording::DiskFull, Recording::NoMic,
    ];

    pub fn from_u8(value: u8) -> Self {
        Self::ALL.into_iter().find(|s| *s as u8 == value).unwrap_or(Recording::Idle)
    }

    /// A capture owns the microphone, from START until the host's last ACK.
    pub const fn live(self) -> bool {
        matches!(self, Recording::Opening | Recording::Active | Recording::Saving)
    }
}

fn activate(ui: &UiState, out: &mut Update) {
    if ui.recording != Recording::Saving {
        out.toggle_recording = true;
        out.dirty = true;
    }
}

pub(super) fn on_control(ui: &UiState, control: Control, out: &mut Update) -> bool {
    if !ui.global.shift && control == Control::Button(Button::Enter, Edge::Press) {
        activate(ui, out);
    }
    control != Control::Button(Button::Cancel, Edge::Press)
}

pub(super) fn hit(x: i32, y: i32) -> Option<Target> {
    ACTION.contains(x, y).then_some(Target::tap(ACTION, 0))
}

pub(super) fn on_touch(ui: &UiState, act: TouchAct, out: &mut Update) {
    if act == TouchAct::Activate {
        activate(ui, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Touch, TouchPhase, Wheel};
    use crate::deck::msg::{Event, FaceEntry, HostMsg, Template};
    use crate::power::{Policy, Screen};

    fn fresh() -> std::boxed::Box<UiState> {
        let mut ui = std::boxed::Box::new(UiState::new());
        ui.reset();
        ui
    }

    fn apply(ui: &mut UiState, control: Control, at: u32) -> Update {
        let mut out = Update::new();
        ui.apply(control, at, &mut out);
        out
    }

    fn switch(ui: &mut UiState, wheel: Wheel, at: u32) {
        apply(ui, Control::Button(Button::Shift, Edge::Press), at);
        let out = apply(ui, Control::Wheel(wheel), at + 5);
        assert!(!out.toggle_recording);
        apply(ui, Control::Button(Button::Shift, Edge::Release), at + 12);
        ui.tick(at + 300, 280, true, &mut Update::new());
    }

    fn touch(ui: &mut UiState, phase: TouchPhase, x: u16, y: u16, at: u32) -> Update {
        apply(ui, Control::Touch(Touch { phase, x, y }), at)
    }

    #[test]
    fn enter_and_touch_toggle_once_across_navigation_ptt_and_sleep() {
        let mut ui = fresh();
        ui.on_face(Template::Arcade);
        switch(&mut ui, Wheel::Cw, 100);
        assert_eq!(ui.current_face().template, Template::Recording);
        let enter = |edge| Control::Button(Button::Enter, edge);
        let start = apply(&mut ui, enter(Edge::Press), 420);
        assert!(start.toggle_recording && start.deck_events().next().is_none());
        assert!(!apply(&mut ui, enter(Edge::Release), 430).toggle_recording);
        ui.recording = Recording::Active;
        switch(&mut ui, Wheel::Ccw, 720);
        assert_eq!(ui.current_face().template, Template::Arcade);
        let ptt = apply(&mut ui, Control::Button(Button::PushToTalk, Edge::Press), 1100);
        assert!(!ptt.toggle_recording && ui.global.ptt.is_none());
        assert!(!ptt.deck_events().any(|event| matches!(event, Event::Ptt { .. })));
        apply(&mut ui, Control::Button(Button::PushToTalk, Edge::Release), 1120);
        // Where PTT would talk, the press is answered, not swallowed.
        ui.on_face(Template::Agents);
        let ptt = apply(&mut ui, Control::Button(Button::PushToTalk, Edge::Press), 1200);
        assert!(ptt.dirty && ui.global.ptt.is_none());
        assert!(!ptt.deck_events().any(|event| matches!(event, Event::Ptt { .. })));
        assert_eq!(ui.notify.toast.map(|t| t.kind), Some(super::super::notify::ToastKind::RecordingBusy));
        apply(&mut ui, Control::Button(Button::PushToTalk, Edge::Release), 1220);
        ui.on_face(Template::Arcade);
        let mut power = Policy::new(0);
        assert_eq!(power.tick(180_000), Screen::Off);
        let mut tick = Update::new();
        ui.tick(180_000, 180_000, false, &mut tick);
        assert!(!tick.toggle_recording && !tick.wake);
        assert_eq!(ui.recording, Recording::Active);
        ui.on_face(Template::Arcade);
        switch(&mut ui, Wheel::Cw, 180_500);
        assert!(!touch(&mut ui, TouchPhase::Down, 240, 300, 181_000).toggle_recording);
        assert!(touch(&mut ui, TouchPhase::Up, 240, 300, 181_050).toggle_recording);
        ui.recording = Recording::Saving;
        assert!(!apply(&mut ui, enter(Edge::Press), 181_100).toggle_recording);
        apply(&mut ui, enter(Edge::Release), 181_120);
        ui.recording = Recording::Saved;
        assert!(!touch(&mut ui, TouchPhase::Down, 240, 300, 181_200).toggle_recording);
        assert!(!touch(&mut ui, TouchPhase::Cancel, 240, 300, 181_210).toggle_recording);
        assert!(apply(&mut ui, enter(Edge::Press), 181_300).toggle_recording);
    }

    #[test]
    fn full_and_old_profiles_restore_without_consuming_a_slot_or_losing_the_recorder() {
        let mut ui = fresh();
        let profile = ui.global.strip;
        let count = ui.global.strip_len;
        ui.host(&HostMsg::Hello { v: 1, sid: 9, minute_of_day: None }, 5, &mut Update::new());
        ui.on_face(Template::Recording);
        ui.recording = Recording::Active;
        let mut full = profile;
        full[7] = profile[6];
        full[6] = FaceEntry::new(8, Template::Timer, "My timer");
        let mut no_arcade = profile;
        no_arcade[5] = profile[6];
        let mut moved = profile;
        moved.swap(1, 5);
        for (list, count) in [(full, 8), (no_arcade, 6), (moved, count), (profile, count), (profile, count)] {
            ui.host(&HostMsg::Faces { list, count }, 15, &mut Update::new());
            assert_eq!(ui.current_face().template, Template::Recording);
            assert_eq!(ui.recording, Recording::Active);
            let entries: std::vec::Vec<_> = (0..ui.strip_len()).filter_map(|i| ui.face_at(i)).collect();
            assert_eq!(entries.iter().filter(|face| face.template == Template::Recording).count(), 1);
            let recorder = entries.iter().position(|f| f.template == Template::Recording).unwrap();
            let next = if list[..count as usize].iter().any(|f| f.template == Template::Arcade) {
                Template::Arcade
            } else {
                Template::Settings
            };
            assert_eq!(entries[recorder + 1].template, next);
            let persisted: std::vec::Vec<_> = entries.into_iter()
                .filter(|f| !matches!(f.template, Template::Recording)).collect();
            assert_eq!(persisted, list[..count as usize]);
        }
        assert_eq!(super::super::settings::rows(1), 1);
        ui.set_connected(false, &mut Update::new());
        ui.recording = Recording::Interrupted; // mic capture observed the source link drop
        ui.set_connected(true, &mut Update::new());
        ui.host(&HostMsg::Hello { v: 1, sid: 10, minute_of_day: None }, 20, &mut Update::new());
        assert_eq!(ui.current_face().template, Template::Recording);
        assert_eq!(ui.recording, Recording::Interrupted);
        assert!(apply(&mut ui, Control::Button(Button::Enter, Edge::Press), 350).toggle_recording);
    }
}
