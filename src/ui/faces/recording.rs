//! The status and single start/stop control of the long recorder.
use crate::display::Band;
use crate::ui::{
    font::{self, Align, Font}, kit, layout::Rect, signature::SigBuilder,
    state::{recording::{Recording, ACTION}, UiState}, theme,
};

fn labels(ui: &UiState) -> (&'static str, &'static str, u32) {
    use Recording::*;
    match ui.recording {
        Opening => ("Connecting", "Stop recording", theme::AMBER),
        Active => ("RECORDING", "Stop recording", theme::RED),
        Saving => ("Saving", "", theme::AMBER),
        Saved => ("Recording saved", "Start", theme::GREEN),
        Interrupted => ("Recording interrupted", "Retry", theme::AMBER),
        Busy => ("Mic busy", "Retry", theme::AMBER),
        NeedsApp => ("Connect App", "Retry", theme::AMBER),
        DiskFull => ("Computer disk full", "Retry", theme::AMBER),
        NoMic => ("No microphone", "", theme::GRAY),
        Idle if !ui.deck.host_present => ("Connect App", "Start", theme::GRAY),
        Idle => ("Ready to record", "Start", theme::GREEN),
    }
}

pub fn draw(band: &mut Band, ui: &UiState) {
    band.fill(kit::rgb(theme::CANVAS));
    kit::header(band, ui.tr("Recording"), kit::header_right(ui, kit::HeaderRight::Text(ui.tr("24 h"))));
    let (status, action, color) = labels(ui);
    kit::outline(band, Rect::new(207, 103, 66, 66), 33, color, 2);
    kit::dot(band, 240, 136, 16, color);
    font::draw(band, Font::Title, 240, 226, ui.tr(status), theme::TEXT_PRIMARY,
        Some(theme::CANVAS), 400, Align::Center);
    if !action.is_empty() {
        kit::card(band, ACTION, true, false);
        font::draw(band, Font::Name, 240, 314, ui.tr(action), theme::TEXT_PRIMARY,
            Some(theme::CARD_FILL), ACTION.width() - 40, Align::Center);
        kit::hint_bar_localized(band, &[kit::Hint { key: "ENTER", label: action }], ui.language);
    }
}

pub fn signature(ui: &UiState, sig: &mut SigBuilder) {
    sig.region(Rect::SCREEN, ui.recording as u32 | (u32::from(ui.deck.host_present) << 8)
        | (u32::from(ui.battery.percentage().unwrap_or(100)) << 16));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_labels_fit_the_firmware_fonts_in_all_languages() {
        let mut ui = std::boxed::Box::new(UiState::new());
        ui.reset();
        for language in crate::ui::i18n::Language::ALL {
            ui.language = language;
            assert!(font::measure(Font::Label, ui.tr("24 h")) <= 80, "{language:?} 24 h");
            for state in Recording::ALL {
                ui.recording = state;
                for online in [false, true] {
                    ui.deck.host_present = online;
                    let (status, action, _) = labels(&ui);
                    assert!(font::measure(Font::Title, ui.tr(status)) <= 400, "{language:?} {status}");
                    assert!(font::measure(Font::Name, ui.tr(action)) <= ACTION.width() - 40, "{language:?} {action}");
                }
            }
        }
    }

    #[test]
    fn every_recording_state_round_trips_through_its_byte() {
        for state in Recording::ALL {
            assert_eq!(Recording::from_u8(state as u8), state);
        }
        assert_eq!(Recording::from_u8(200), Recording::Idle);
    }
}
