//! Content-free failure history. Raw engine messages are classified and discarded.
use deck_model::Ts;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureReason {
    OfflineLanguage,
    NoMicrophone,
    MicrophoneRefused,
    NoEngine,
    Busy,
    NoAudio,
    Timeout,
    BothFailed,
    NoSpeech,
    AssetsMissing,
    SpeechDisabled,
    SpeechUnauthorized,
    SpeechConnection,
    Cancelled,
    Engine,
    Unknown,
}

impl FailureReason {
    pub fn classify(code: &str, message: Option<&str>) -> Self {
        let message = message.unwrap_or("").to_ascii_lowercase();
        if message.contains("conol and local recognition failed")
            || message.contains("the companion did not transcribe")
        {
            return Self::BothFailed;
        }
        if message.contains("timed out") || message.contains("timeout") {
            return Self::Timeout;
        }
        // Apple's numeric codes may arrive directly mid-session, or inside an
        // `engine` final. Only recognise our numeric prefix, never retain prose.
        let apple = if code == "engine" {
            message
                .strip_prefix("apple speech error ")
                .and_then(|s| s.split(':').next())
                .unwrap_or("")
        } else {
            code
        };
        match apple {
            "1110" => return Self::NoSpeech,
            "102" => return Self::AssetsMissing,
            "201" => return Self::SpeechDisabled,
            "1700" => return Self::SpeechUnauthorized,
            "1100" => return Self::Busy,
            "1101" | "1107" => return Self::SpeechConnection,
            "301" => return Self::Cancelled,
            "300" | "203" => return Self::Engine,
            _ => {}
        }
        match code {
            "no_on_device" => Self::OfflineLanguage,
            "no_device" | "device_gone" => Self::NoMicrophone,
            "device_refused" => Self::MicrophoneRefused,
            "no_engine" => Self::NoEngine,
            "audio_busy" => Self::Busy,
            "mic unavailable" | "no_audio" => Self::NoAudio,
            "timeout" => Self::Timeout,
            "engine" => Self::Engine,
            _ => Self::Unknown,
        }
    }

    pub const fn guidance(self) -> (&'static str, &'static str) {
        match self {
            Self::OfflineLanguage => (
                "Apple's recogniser cannot recognise this language offline on this Mac.",
                "Use Whisper or choose a language that supports offline recognition.",
            ),
            Self::NoMicrophone => (
                "No microphone is available.",
                "Reconnect the deck or select an available microphone, then try again.",
            ),
            Self::MicrophoneRefused => (
                "The microphone could not be opened.",
                "Check microphone permission and reconnect the input device.",
            ),
            Self::NoEngine => (
                "No speech recognition engine is available.",
                "Download the Whisper model in Recognition, then try again.",
            ),
            Self::Busy => (
                "Speech recognition is still in progress.",
                "Wait for it to finish, then try again.",
            ),
            Self::NoAudio => (
                "The microphone started but no sound arrived.",
                "Check the microphone connection and mute setting, then try again.",
            ),
            Self::Timeout => (
                "Speech recognition timed out.",
                "Try a shorter recording; check the model status and try again.",
            ),
            Self::BothFailed => (
                "Local and Conol speech recognition both failed.",
                "Check the local model and Conol connection, then try again.",
            ),
            Self::NoSpeech => (
                "Apple's recogniser detected no speech (1110).",
                "Check the microphone and speech language, then speak clearly and try again.",
            ),
            Self::AssetsMissing => (
                "Apple's speech recognition assets are missing (102).",
                "Use Whisper or install the language's Dictation resources in System Settings.",
            ),
            Self::SpeechDisabled => (
                "Siri or Dictation is disabled (201).",
                "Enable Dictation in System Settings or use Whisper.",
            ),
            Self::SpeechUnauthorized => (
                "Apple speech recognition is not authorised (1700).",
                "Allow Speech Recognition in System Settings or use Whisper.",
            ),
            Self::SpeechConnection => (
                "The connection to Apple's speech process was interrupted.",
                "Try again; if it persists, restart the background service or use Whisper.",
            ),
            Self::Cancelled => (
                "Apple speech recognition was cancelled (301).",
                "Try recording again.",
            ),
            Self::Engine => (
                "The speech recognition engine returned an error.",
                "Check the recognition model and speech language, then try again.",
            ),
            Self::Unknown => (
                "Speech recognition failed for an unknown reason.",
                "Check the microphone and recognition settings, then try again.",
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceFailure {
    pub code: String,
    pub at: Ts,
    pub engine: String,
    pub locale: String,
    pub language: String,
    pub reason: FailureReason,
}

impl VoiceFailure {
    pub fn notice(&self) -> String {
        let (reason, remedy) = self.reason.guidance();
        format!("Last press failed: {reason} {remedy}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_current_failure_code_has_a_reason_and_remedy() {
        for code in [
            "no_on_device",
            "no_device",
            "device_gone",
            "device_refused",
            "no_engine",
            "engine",
            "audio_busy",
            "mic unavailable",
            "no_audio",
            "timeout",
            "102",
            "201",
            "300",
            "301",
            "203",
            "1100",
            "1101",
            "1107",
            "1110",
            "1700",
        ] {
            let reason = FailureReason::classify(code, None);
            assert_ne!(reason, FailureReason::Unknown, "{code}");
            let (why, fix) = reason.guidance();
            assert!(!why.is_empty() && !fix.is_empty(), "{code}");
        }
        assert_eq!(
            FailureReason::classify("engine", Some("Apple speech error 1110: private text")),
            FailureReason::NoSpeech
        );
        assert_eq!(
            FailureReason::classify("engine", Some("Speech recognition timed out")),
            FailureReason::Timeout
        );
        assert_eq!(
            FailureReason::classify("engine", Some("Conol and local recognition failed")),
            FailureReason::BothFailed
        );
        assert_eq!(
            FailureReason::classify("future_code", None),
            FailureReason::Unknown
        );
    }
}
