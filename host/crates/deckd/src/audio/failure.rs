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
    pub fn warn(&self, code: &str) {
        warn(
            code,
            self.engines,
            &self.locale,
            self.allow_server,
            self.input,
            self.transport,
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
        "102" => "apple_102",
        "201" => "apple_201",
        "300" => "apple_300",
        "301" => "apple_301",
        "203" => "apple_203",
        "1100" => "apple_1100",
        "1101" => "apple_1101",
        "1107" => "apple_1107",
        "1110" => "apple_1110",
        "1700" => "apple_1700",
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
    tracing::warn!(
        code = code(code_value),
        selected_engine = engine(engines.selected),
        actual_engine = engine(engines.actual),
        locale = locale(language),
        allow_server,
        input_kind,
        whisper_idle,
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
            );
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        for fields in events.iter() {
            assert_eq!(fields.len(), 8);
            for (field, value) in fields {
                let allowed: &[&str] = match field.as_str() {
                    "message" => &["speech recognition failed"],
                    "code" => &["no_on_device", "other"],
                    "selected_engine" => &["whisper", "unknown"],
                    "actual_engine" => &["apple", "unknown"],
                    "locale" => &["zh_cn", "other"],
                    "allow_server" => &["false", "true"],
                    "input_kind" => &["deck_ble", "system_microphone"],
                    "whisper_idle" => &["model_absent", "unavailable"],
                    _ => panic!("unexpected field {field}"),
                };
                assert!(allowed.contains(&value.as_str()), "{field}={value}");
            }
        }
    }
}
