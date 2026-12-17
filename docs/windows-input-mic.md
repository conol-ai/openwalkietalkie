# Windows dictation with the deck microphone

The deck already transports microphone audio over vendor HID on USB and its
own GATT characteristic on Bluetooth. Windows dictation apps typically select
a system capture endpoint, so they cannot select the deck directly. A
user-installed virtual audio cable provides a playback endpoint for the
bridge and a capture endpoint for the input method.

    Deck microphone -> existing deck audio protocol -> PCM -> cable playback
    Cable recording endpoint -> input method -> focused text field

The input method keeps ownership of transcription, cleanup, and text
insertion. The bridge forwards audio only during an explicitly started
session. It neither saves audio nor changes Windows' default microphone.

## First experiment: USB audio and a configurable toggle

`tools/windows-input-mic.py` is an isolated bench tool. It asks the deck to
start a timed capture using its existing USB microphone commands. The tool
runs separately from `deckd` and requires the service to be stopped to avoid
two applications driving the same audio link. It does not update firmware.

Use Windows, one USB-connected deck, a working virtual audio cable, and a
dictation app configured to capture from that cable. In Typeless select the
cable's recording endpoint in Settings. If an input method uses the system
default microphone, select the cable in Windows before running the test and
restore your previous input afterwards. Use a text field in a non-elevated
app. The experiment injects a Windows keystroke, so the input method must
accept synthetic shortcuts. If it ignores Right Alt, configure a different
toggle in the input method and pass that same shortcut to the tool.

Install the test dependencies in a virtual environment, then list WASAPI
playback endpoints and pass the exact cable playback name:

```powershell
python -m pip install hidapi sounddevice
python tools/windows-input-mic.py --list-outputs
python tools/windows-input-mic.py --output 'CABLE Input (VB-Audio Virtual Cable)' --hotkey right-alt --seconds 10
```

The countdown gives you time to focus the text field. The short capture is
bounded by the firmware and the host. The shortcut starts and stops the
input method; the tool does not type text or press Enter. Ctrl+C stops a
capture and closes the USB subscription. The endpoint name above is an
example; choose your installed cable, not the computer speakers. Exit the
experiment before restarting `deckd`.

## Integrate in three changes

1. **Audio output in deckd.** Reuse `BleCapture` and `BleAudio` for USB and BLE,
   including the existing decoder and microphone start/stop messages. Add a
   Windows WASAPI sender with an explicitly selected playback endpoint.
   Keep the microphone exclusive to one route for each recording. Feed the
   cable and skip ASR for external dictation. The current agent path keeps its
   existing audio engine. A disconnect must stop capture and discard any
   queued audio. Keep the buffer bounded and report overruns.
2. **Trigger and recording state.** Start with an assignable Macropad button
   that sends a device event. A first tap arms the cable and triggers the
   configured input-method shortcut; a second tap closes the stream, drains
   the cable, and triggers the stop shortcut. Retain normal PTT for agents.
   Reuse the Windows keystroke dispatcher, with an explicit bare Right Alt
   mapping and a configurable chord. Verify that duplicate events and
   device loss cannot send a second stop. A user must be able to see whether
   the microphone is active. A duration limit applies even if the handoff
   or input method fails.
3. **Settings and end-to-end verification.** Add a disabled-by-default
   Windows setting for the playback endpoint, trigger, and shortcut. Guide
   the user to select the cable's capture endpoint in their input method.
   Verify real audio and the rewritten result in a focused text field with
   WeChat Input and Typeless, including USB/BLE, ordinary agent PTT, and
   failure when the cable is removed. Only claim compatibility after those
   tests. The bench tool does not validate those integrations by itself.

The initial experiment deliberately uses a separate timed capture so that
it can check the two platform assumptions (audio endpoint and synthetic
toggle) before changing the production PTT state machine. Its Python ADPCM
decoder is only for the bench; the production bridge will use the existing
Rust capture path.
