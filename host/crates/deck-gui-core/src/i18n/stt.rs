//! Speech-recognition guidance, translated explicitly for all supported languages.
use super::Entry;
pub const STRINGS: &[Entry] = &[

    ("Apple's recogniser cannot recognise this language offline on this Mac.", "Apple 识别器无法在这台 Mac 上离线识别此语言。", "Apple 辨識器無法在這台 Mac 上離線辨識此語言。", "この Mac では Apple の認識でこの言語をオフライン認識できません。"),
    ("Use Whisper or choose a language that supports offline recognition.", "使用 Whisper，或选择支持离线识别的语言。", "使用 Whisper，或選擇支援離線辨識的語言。", "Whisper を使うか、オフライン認識に対応する言語を選んでください。"),
    ("No microphone is available.", "没有可用的麦克风。", "沒有可用的麥克風。", "使用できるマイクがありません。"),
    ("Reconnect the deck or select an available microphone, then try again.", "重新连接设备或选择可用的麦克风，然后重试。", "重新連接裝置或選擇可用的麥克風，然後重試。", "デバイスを再接続するか、使用できるマイクを選んで再試行してください。"),
    ("The microphone could not be opened.", "无法开启麦克风。", "無法開啟麥克風。", "マイクを開けませんでした。"),
    ("Check microphone permission and reconnect the input device.", "检查麦克风权限并重新连接输入设备。", "檢查麥克風權限並重新連接輸入裝置。", "マイクの権限を確認し、入力デバイスを再接続してください。"),
    ("No speech recognition engine is available.", "没有可用的语音识别引擎。", "沒有可用的語音辨識引擎。", "使用できる音声認識エンジンがありません。"),
    ("Install a build that includes speech recognition, then try again.", "请安装包含语音识别功能的应用构建版本，然后重试。", "請安裝包含語音辨識功能的應用程式建置版本，然後重試。", "音声認識を含むビルドをインストールして再試行してください。"),
    ("Speech recognition is still in progress.", "语音识别仍在进行。", "語音辨識仍在進行。", "音声認識がまだ進行中です。"),
    ("Wait for it to finish, then try again.", "等待识别完成后重试。", "等待辨識完成後重試。", "認識が完了してから再試行してください。"),
    ("The microphone started but no sound arrived.", "麦克风已开启，但没有收到声音。", "麥克風已開啟，但沒有收到聲音。", "マイクは開始しましたが、音声が届きませんでした。"),
    ("Check the microphone connection and mute setting, then try again.", "检查麦克风连接和静音设置，然后重试。", "檢查麥克風連接和靜音設定，然後重試。", "マイクの接続とミュート設定を確認して再試行してください。"),
    ("Speech recognition timed out.", "语音识别超时。", "語音辨識逾時。", "音声認識がタイムアウトしました。"),
    ("Try a shorter recording; check the model status and try again.", "尝试缩短录音，检查模型状态，然后重试。", "嘗試縮短錄音，檢查模型狀態，然後重試。", "録音を短くし、モデルの状態を確認して再試行してください。"),
    ("Local and Conol speech recognition both failed.", "本机和 Conol 的语音识别都失败了。", "本機和 Conol 的語音辨識都失敗了。", "ローカルと Conol の音声認識が両方失敗しました。"),
    ("Check the local model and Conol connection, then try again.", "检查本机模型和 Conol 连接，然后重试。", "檢查本機模型和 Conol 連線，然後重試。", "ローカルモデルと Conol の接続を確認して再試行してください。"),
    ("Apple's recogniser detected no speech (1110).", "Apple 识别器未检测到语音（1110）。", "Apple 辨識器未偵測到語音（1110）。", "Apple の認識で音声を検出できませんでした（1110）。"),
    ("Check the microphone and speech language, then speak clearly and try again.", "检查麦克风和识别语言，清晰说话后重试。", "檢查麥克風和辨識語言，清晰說話後重試。", "マイクと言語を確認し、はっきり話して再試行してください。"),
    ("Apple's speech recognition assets are missing (102).", "缺少 Apple 语音识别资源（102）。", "缺少 Apple 語音辨識資源（102）。", "Apple の音声認識リソースがありません（102）。"),
    ("Use Whisper or install the language's Dictation resources in System Settings.", "使用 Whisper，或在系统设置中安装此语言的听写资源。", "使用 Whisper，或在系統設定中安裝此語言的聽寫資源。", "Whisper を使うか、システム設定でこの言語の音声入力リソースをインストールしてください。"),
    ("Siri or Dictation is disabled (201).", "Siri 或听写已停用（201）。", "Siri 或聽寫已停用（201）。", "Siri または音声入力が無効です（201）。"),
    ("Enable Dictation in System Settings or use Whisper.", "在系统设置中启用听写，或使用 Whisper。", "在系統設定中啟用聽寫，或使用 Whisper。", "システム設定で音声入力を有効にするか、Whisper を使ってください。"),
    ("Apple speech recognition is not authorised (1700).", "Apple 语音识别尚未获得授权（1700）。", "Apple 語音辨識尚未獲得授權（1700）。", "Apple の音声認識が許可されていません（1700）。"),
    ("Allow Speech Recognition in System Settings or use Whisper.", "在系统设置中允许语音识别，或使用 Whisper。", "在系統設定中允許語音辨識，或使用 Whisper。", "システム設定で音声認識を許可するか、Whisper を使ってください。"),
    ("The connection to Apple's speech process was interrupted.", "与 Apple 语音进程的连接中断。", "與 Apple 語音程序的連線中斷。", "Apple の音声プロセスとの接続が切れました。"),
    ("Try again; if it persists, restart the background service or use Whisper.", "请重试；如果仍然失败，请重启后台服务或使用 Whisper。", "請重試；如果仍然失敗，請重新啟動背景服務或使用 Whisper。", "再試行し、解決しない場合はバックグラウンドサービスを再起動するか Whisper を使ってください。"),
    ("Apple speech recognition was cancelled (301).", "Apple 语音识别已取消（301）。", "Apple 語音辨識已取消（301）。", "Apple の音声認識がキャンセルされました（301）。"),
    ("Try recording again.", "请重新录音。", "請重新錄音。", "もう一度録音してください。"),
    ("The speech recognition engine returned an error.", "语音识别引擎返回了错误。", "語音辨識引擎傳回了錯誤。", "音声認識エンジンでエラーが発生しました。"),
    ("Check the recognition model and speech language, then try again.", "检查识别模型和语言，然后重试。", "檢查辨識模型和語言，然後重試。", "認識モデルと言語を確認して再試行してください。"),
    ("Speech recognition failed for an unknown reason.", "语音识别因未知原因失败。", "語音辨識因未知原因失敗。", "原因不明の音声認識エラーが発生しました。"),
    ("Check the microphone and recognition settings, then try again.", "检查麦克风和识别设置，然后重试。", "檢查麥克風和辨識設定，然後重試。", "マイクと認識設定を確認して再試行してください。"),
    ("Last press failed: {0} {1}", "上次按键识别失败：{0}{1}", "上次按鍵辨識失敗：{0}{1}", "前回のボタン操作で認識に失敗しました: {0} {1}"),
    ("Whisper is selected. Waiting for model status.", "已选择 Whisper，正在读取模型状态。", "已選擇 Whisper，正在讀取模型狀態。", "Whisper が選択されています。モデルの状態を確認しています。"),
    ("Whisper is downloading ({0}%).", "Whisper 正在下载（{0}%）。", "Whisper 正在下載（{0}%）。", "Whisper をダウンロード中です（{0}%）。"),
    ("Whisper is downloading.", "Whisper 正在下载。", "Whisper 正在下載。", "Whisper をダウンロード中です。"),
    ("Whisper is selected but could not load.", "已选择 Whisper，但模型加载失败。", "已選擇 Whisper，但模型載入失敗。", "Whisper が選択されていますが、モデルを読み込めませんでした。"),
    ("Whisper is selected and loading.", "已选择 Whisper，正在加载模型。", "已選擇 Whisper，正在載入模型。", "Whisper が選択され、読み込み中です。"),
    ("Whisper is selected but its model is not downloaded.", "已选择 Whisper，但尚未下载模型。", "已選擇 Whisper，但尚未下載模型。", "Whisper が選択されていますが、モデルが未ダウンロードです。"),
    ("Whisper is selected but is not ready. Check the model status.", "已选择 Whisper，但尚未就绪。请检查模型状态。", "已選擇 Whisper，但尚未就緒。請檢查模型狀態。", "Whisper が選択されていますが、準備ができていません。モデルの状態を確認してください。"),
    ("Agent-directed presses will fail while Whisper is not ready: Apple cannot recognise this language offline. Wait for Whisper to finish, or choose an offline language. Conol chats may still use Conol's recogniser.", "Whisper 就绪前，发给助手的按键会失败，因为 Apple 无法离线识别此语言。请等待 Whisper 完成，或选择可离线识别的语言。Conol 对话仍可能由 Conol 识别。", "Whisper 就緒前，發給助理的按鍵會失敗，因為 Apple 無法離線辨識此語言。請等待 Whisper 完成，或選擇可離線辨識的語言。Conol 對話仍可能由 Conol 辨識。", "Whisper の準備ができるまで、エージェント宛ての操作は失敗します。Apple はこの言語をオフライン認識できません。Whisper の完了を待つか、対応言語を選んでください。Conol チャットは Conol の認識を使える場合があります。"),
    ("Agent-directed presses will fail: Apple cannot recognise this language offline. Download or retry the Whisper model, or choose an offline language. Conol chats may still use Conol's recogniser.", "发给助手的按键会失败，因为 Apple 无法离线识别此语言。请下载或重试 Whisper 模型，或选择可离线识别的语言。Conol 对话仍可能由 Conol 识别。", "發給助理的按鍵會失敗，因為 Apple 無法離線辨識此語言。請下載或重試 Whisper 模型，或選擇可離線辨識的語言。Conol 對話仍可能由 Conol 辨識。", "エージェント宛ての操作は失敗します。Apple はこの言語をオフライン認識できません。Whisper モデルをダウンロードし直すか、対応言語を選んでください。Conol チャットは Conol の認識を使える場合があります。"),
    ("Apple cannot recognise this language offline on this Mac. Use Whisper or choose an offline language. Server recognition can only be enabled in config.toml and sends speech off this Mac.", "Apple 无法在这台 Mac 上离线识别此语言。请使用 Whisper 或选择可离线识别的语言。联网识别只能在 config.toml 中启用，启用后会将语音发送到此 Mac 之外。", "Apple 無法在這台 Mac 上離線辨識此語言。請使用 Whisper 或選擇可離線辨識的語言。連網辨識只能在 config.toml 中啟用，啟用後會將語音傳送到此 Mac 之外。", "この Mac では Apple はこの言語をオフライン認識できません。Whisper または対応言語を使ってください。サーバー認識は config.toml でのみ有効にでき、音声がこの Mac の外部に送信されます。"),
    ("Use Whisper", "使用 Whisper", "使用 Whisper", "Whisper を使う"),
    ("Download Whisper model", "下载 Whisper 模型", "下載 Whisper 模型", "Whisper モデルをダウンロード"),
    ("{0} — Requires network", "{0} — 需要联网", "{0} — 需要連網", "{0} — ネット接続が必要"),
    ("Model removed. Apple's recogniser remains selected.", "模型已移除。仍选用 Apple 识别器。", "模型已移除。仍選用 Apple 辨識器。", "モデルを削除しました。Apple の認識が引き続き選択されています。"),
    ("{0} Apple's recogniser handles agent-directed presses until Whisper is ready.", "{0}Whisper 就绪前，发给助手的按键由 Apple 识别器处理。", "{0}Whisper 就緒前，發給助理的按鍵由 Apple 辨識器處理。", "{0} Whisper の準備ができるまで、エージェント宛ての操作は Apple が認識します。"),
    ("{0} {1}", "{0}{1}", "{0}{1}", "{0}{1}"),
];

#[test]
fn every_stt_message_is_translated_in_every_language() {
    let removal = super::auxiliary::STRINGS.iter().filter(|entry|
        entry.0 == "Model removed. Whisper remains selected; Apple's recogniser handles presses until the model is ready.").collect::<Vec<_>>();
    assert_eq!(removal.len(), 1);
    for &(english, simplified, traditional, japanese) in STRINGS.iter().chain(removal) {
        for translated in [simplified, traditional, japanese] {
            assert!(!translated.is_empty() && translated != english, "{english}");
            for placeholder in ["{0}", "{1}"] {
                assert_eq!(
                    english.contains(placeholder),
                    translated.contains(placeholder),
                    "{english}"
                );
            }
        }
    }
}
