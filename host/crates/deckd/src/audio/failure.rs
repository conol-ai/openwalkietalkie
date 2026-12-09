//! Failure diagnostics accept arbitrary error/config strings but only log closed values.
use deck_model::{VoiceInput, VoiceTransport};

#[derive(Clone, Copy, Debug)]
pub struct Engines {
    pub selected: &'static str,
    pub actual: &'static str,
    pub whisper_idle: &'static str,
}

impl Default for Engines {
    fn default() -> Self {
        Self {
            selected: "unknown",
            actual: "unknown",
            whisper_idle: "unavailable",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Context {
    pub engines: Engines,
    pub locale: String,
    pub allow_server: bool,
    pub input: VoiceInput,
    pub transport: VoiceTransport,
}

impl Context {
    pub fn warn(&self, code: &str, message: Option<&str>) {
        warn(
            code,
            self.engines,
            &self.locale,
            self.allow_server,
            self.input,
            self.transport,
            message,
        );
    }
}

pub fn engine(value: &str) -> &'static str {
    match value {
        "apple" => "apple",
        "whisper" => "whisper",
        "none" => "none",
        _ => "unknown",
    }
}

fn code(value: &str) -> &'static str {
    match value {
        "no_on_device" => "no_on_device",
        "no_device" => "no_device",
        "device_refused" => "device_refused",
        "no_engine" => "no_engine",
        "audio_busy" => "audio_busy",
        "engine" => "engine",
        "mic unavailable" => "no_audio",
        "device_gone" => "device_gone",
        value if value.parse::<i64>().is_ok() => "engine",
        _ => "other",
    }
}

// Locale is user-editable. Log only a known locale enum, never its raw value.
fn locale(value: &str) -> &'static str {
    match value.replace('_', "-").to_ascii_lowercase().as_str() {
        "en-us" => "en_us",
        "en-gb" => "en_gb",
        "zh-cn" => "zh_cn",
        "zh-tw" => "zh_tw",
        "zh-hk" => "zh_hk",
        "ja-jp" => "ja_jp",
        "ko-kr" => "ko_kr",
        "fr-fr" => "fr_fr",
        "de-de" => "de_de",
        "es-es" => "es_es",
        "it-it" => "it_it",
        "pt-br" => "pt_br",
        "ru-ru" => "ru_ru",
        "auto" => "auto",
        "ar-sa" => "ar_sa",
        "ca-es" => "ca_es",
        "cs-cz" => "cs_cz",
        "da-dk" => "da_dk",
        "el-gr" => "el_gr",
        "en-au" => "en_au",
        "en-ca" => "en_ca",
        "en-in" => "en_in",
        "en-ie" => "en_ie",
        "en-nz" => "en_nz",
        "en-sg" => "en_sg",
        "en-za" => "en_za",
        "es-cl" => "es_cl",
        "es-co" => "es_co",
        "es-mx" => "es_mx",
        "es-us" => "es_us",
        "fi-fi" => "fi_fi",
        "fr-be" => "fr_be",
        "fr-ca" => "fr_ca",
        "fr-ch" => "fr_ch",
        "de-at" => "de_at",
        "de-ch" => "de_ch",
        "he-il" => "he_il",
        "hi-in" => "hi_in",
        "hr-hr" => "hr_hr",
        "hu-hu" => "hu_hu",
        "id-id" => "id_id",
        "ms-my" => "ms_my",
        "nb-no" => "nb_no",
        "nl-be" => "nl_be",
        "nl-nl" => "nl_nl",
        "pl-pl" => "pl_pl",
        "pt-pt" => "pt_pt",
        "ro-ro" => "ro_ro",
        "sk-sk" => "sk_sk",
        "sv-se" => "sv_se",
        "th-th" => "th_th",
        "tr-tr" => "tr_tr",
        "uk-ua" => "uk_ua",
        "vi-vn" => "vi_vn",
        _ => "other",
    }
}

/// No messages, device names/UIDs, model paths, transcripts or audio enter this event.
pub fn warn(
    code_value: &str,
    engines: Engines,
    language: &str,
    allow_server: bool,
    input: VoiceInput,
    transport: VoiceTransport,
    message: Option<&str>,
) {
    let input_kind = match (input, transport) {
        (VoiceInput::Mac, _) => "system_microphone",
        (VoiceInput::Deck, VoiceTransport::Ble) => "deck_ble",
        (VoiceInput::Deck, VoiceTransport::Coreaudio) => "deck_coreaudio",
    };
    let whisper_idle = match engines.whisper_idle {
        "not_selected" => "not_selected",
        "model_absent" => "model_absent",
        "load_failed" => "load_failed",
        "loading" => "loading",
        "none" => "none",
        _ => "unavailable",
    };
    let message = message.unwrap_or("");
    let timed_out = message.to_ascii_lowercase().contains("timed out");
    let timeout_ms = message
        .strip_prefix("speech recognition timed out after ")
        .and_then(|s| s.strip_suffix(" ms"))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let apple = message
        .strip_prefix("Apple speech error ")
        .and_then(|s| s.split(':').next())
        .and_then(|s| s.split_once(' '));
    let engine_error_domain = match apple.map(|(domain, _)| domain) {
        Some("kAFAssistantErrorDomain") => "apple_assistant",
        Some("kLSRErrorDomain") => "apple_lsr",
        _ => "other",
    };
    let engine_error_code = apple
        .and_then(|(_, code)| code.parse::<i64>().ok())
        .or_else(|| code_value.parse().ok())
        .unwrap_or(0);
    tracing::warn!(
        code = code(code_value),
        selected_engine = engine(engines.selected),
        actual_engine = engine(engines.actual),
        locale = locale(language),
        allow_server,
        input_kind,
        whisper_idle,
        timed_out,
        timeout_ms,
        engine_error_domain,
        engine_error_code,
        "speech recognition failed"
    );
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::{layer::SubscriberExt, Layer};

    type RecordedEvents = Vec<Vec<(String, String)>>;

    #[derive(Clone)]
    struct Capture(Arc<Mutex<RecordedEvents>>);
    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            assert_eq!(*event.metadata().level(), tracing::Level::WARN);
            struct Fields(Vec<(String, String)>);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push((field.name().into(), format!("{value:?}")));
                }
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    self.0.push((field.name().into(), value.into()));
                }
                fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
                    self.0.push((field.name().into(), value.to_string()));
                }
            }
            let mut fields = Fields(Vec::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
    }

    pub(crate) fn capture(action: impl FnOnce()) -> Vec<Vec<(String, String)>> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(
            Capture(events.clone()).with_filter(tracing_subscriber::filter::LevelFilter::WARN),
        );
        tracing::subscriber::with_default(subscriber, action);
        let result = events.lock().unwrap().clone();
        result
    }

    #[test]
    fn every_emitted_enum_token_is_in_the_diagnostics_allowlist() {
        use std::collections::BTreeSet;

        // The mappings accept arbitrary strings. Probe with every literal in
        // their production source, so adding a match arm also adds its input
        // to this test without maintaining a second list of codes/locales.
        // Non-literal fragments simply exercise the catch-all branches.
        let source = include_str!("failure.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let events = capture(|| {
            for candidate in source.split('"').chain(["unrecognised input", "-1100"]) {
                for input in [VoiceInput::Mac, VoiceInput::Deck] {
                    for transport in [VoiceTransport::Ble, VoiceTransport::Coreaudio] {
                        let message = format!("Apple speech error {candidate} 1100: private text");
                        warn(
                            candidate,
                            Engines {
                                selected: candidate,
                                actual: candidate,
                                whisper_idle: candidate,
                            },
                            candidate,
                            false,
                            input,
                            transport,
                            Some(&message),
                        );
                    }
                }
            }
        });
        assert!(!events.is_empty());
        let mut emitted = BTreeSet::new();
        for fields in events {
            for (field, value) in fields {
                if matches!(
                    field.as_str(),
                    "message" | "allow_server" | "timed_out" | "timeout_ms" | "engine_error_code"
                ) {
                    continue;
                }
                let allowed = crate::diagnostics::ENUM_FIELDS
                    .iter()
                    .find(|(key, _)| *key == field)
                    .unwrap_or_else(|| panic!("missing enum field {field}"))
                    .1;
                assert!(
                    allowed.contains(&value.as_str()),
                    "not allowlisted: {field}={value}"
                );
                emitted.insert((field, value));
            }
        }
        // Also require every literal match result to have been reached. A
        // new input/transport arm must extend the exercised variants above;
        // it cannot silently pass merely because no old input reached it.
        for (field, start, end) in [
            ("code", "fn code(", "\n}"),
            ("selected_engine", "pub fn engine(", "\n}"),
            ("actual_engine", "pub fn engine(", "\n}"),
            ("locale", "fn locale(", "\n}"),
            ("input_kind", "let input_kind = match ", "\n    };"),
            ("whisper_idle", "let whisper_idle = match ", "\n    };"),
            (
                "engine_error_domain",
                "let engine_error_domain = match ",
                "\n    };",
            ),
        ] {
            let mapping = source
                .split_once(start)
                .unwrap()
                .1
                .split_once(end)
                .unwrap()
                .0;
            for arm in mapping.split("=>").skip(1) {
                if let Some(result) = arm.trim_start().strip_prefix('"') {
                    let token = result.split('"').next().unwrap();
                    assert!(
                        emitted.contains(&(field.to_string(), token.to_string())),
                        "unexercised match result: {field}={token}"
                    );
                }
            }
        }
    }

    #[test]
    fn failure_warn_contains_only_closed_enums_and_booleans() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Capture(events.clone()));
        tracing::subscriber::with_default(subscriber, || {
            warn(
                "no_on_device",
                Engines {
                    selected: "whisper",
                    actual: "apple",
                    whisper_idle: "model_absent",
                },
                "zh-CN",
                false,
                VoiceInput::Deck,
                VoiceTransport::Ble,
                Some("speech recognition timed out after 30000 ms"),
            );
            warn(
                "private transcript",
                Engines {
                    selected: "private engine",
                    actual: "private engine",
                    whisper_idle: "private reason",
                },
                "private language",
                true,
                VoiceInput::Mac,
                VoiceTransport::Coreaudio,
                Some("private content"),
            );
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        for fields in events.iter() {
            assert_eq!(fields.len(), 12);
            for (field, value) in fields {
                let allowed: &[&str] = match field.as_str() {
                    "message" => &["speech recognition failed"],
                    "code" => &["no_on_device", "other"],
                    "selected_engine" => &["whisper", "unknown"],
                    "actual_engine" => &["apple", "unknown"],
                    "locale" => &["zh_cn", "other"],
                    "allow_server" => &["false", "true"],
                    "input_kind" => &["deck_ble", "system_microphone"],
                    "engine_error_domain" => &["other"],
                    "engine_error_code" => &["0"],
                    "timed_out" => &["true", "false"],
                    "timeout_ms" => &["30000", "0"],
                    "whisper_idle" => &["model_absent", "unavailable"],
                    _ => panic!("unexpected field {field}"),
                };
                assert!(allowed.contains(&value.as_str()), "{field}={value}");
            }
        }
    }
}
