#!/usr/bin/env python3
"""Try the USB deck microphone with a Windows dictation app and an audio cable.

This bench tool needs hidapi and sounddevice. See docs/windows-input-mic.md.
"""

import argparse
import ctypes
from ctypes import wintypes
import importlib.util
from pathlib import Path
import struct
import subprocess
import sys
import time

VOICE = 7
MIC_START = 1
MIC_AUDIO = 2
MIC_END = 3
MIC_CONTROL = 0x10
USB_LISTEN = 0x11
USB_INFO = 0x12
DECK_RATE = 16_000
OUTPUT_RATE = 48_000
STEP = (
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31,
    34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143,
    157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544,
    598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707,
    1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871,
    5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635,
    13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
)
INDEX_DELTA = (-1, -1, -1, -1, 2, 4, 6, 8)


def decode_audio(frame):
    if len(frame) < 7 or frame[5] >= len(STEP):
        raise ValueError("Invalid microphone audio frame")
    predictor, index = struct.unpack_from("<hB", frame, 3)
    for byte in frame[6:]:
        for code in (byte & 15, byte >> 4):
            step = STEP[index]
            magnitude = code & 7
            delta = (step >> 3) + sum(
                step >> shift for bit, shift in ((4, 0), (2, 1), (1, 2))
                if magnitude & bit
            )
            predictor = min(32767, max(-32768, predictor + (-delta if code & 8 else delta)))
            index = min(88, max(0, index + INDEX_DELTA[magnitude]))
            yield predictor


class CableFormat:
    """Convert 16 kHz mono to 48 kHz stereo, preserving frame boundaries."""

    def __init__(self):
        self.previous = None

    def convert(self, samples):
        output = bytearray()
        for sample in samples:
            if self.previous is None:
                self.previous = sample
            for numerator in (1, 2, 3):
                interpolated = ((3 - numerator) * self.previous + numerator * sample) // 3
                output.extend(struct.pack("<hh", interpolated, interpolated))
            self.previous = sample
        return bytes(output)


def parse_hotkey(text):
    """Return Windows virtual keys and their extended-key flags."""
    keys = text.lower().split("+")
    if keys == ["right-alt"]:
        return [(0xA5, True)]
    modifiers = {"ctrl": 0x11, "alt": 0x12, "shift": 0x10}
    prefix, key = keys[:-1], keys[-1]
    if len(set(prefix)) != len(prefix) or any(part not in modifiers for part in prefix):
        raise ValueError("Use right-alt or a key with optional ctrl, alt and shift")
    if len(key) == 1 and key in "abcdefghijklmnopqrstuvwxyz0123456789":
        primary = ord(key.upper())
    elif key.startswith("f") and key[1:] in [str(i) for i in range(1, 25)]:
        primary = 0x6F + int(key[1:])
    else:
        raise ValueError("Use right-alt, a letter, digit, or F1–F24")
    return [(modifiers[part], False) for part in prefix] + [(primary, False)]


def send_hotkey(keys):
    class KeyInput(ctypes.Structure):
        _fields_ = [
            ("vk", wintypes.WORD), ("scan", wintypes.WORD), ("flags", wintypes.DWORD),
            ("time", wintypes.DWORD), ("extra", ctypes.c_size_t),
        ]

    class MouseInput(ctypes.Structure):
        _fields_ = [
            ("x", wintypes.LONG), ("y", wintypes.LONG), ("data", wintypes.DWORD),
            ("flags", wintypes.DWORD), ("time", wintypes.DWORD), ("extra", ctypes.c_size_t),
        ]

    class InputData(ctypes.Union):
        _fields_ = [("key", KeyInput), ("mouse", MouseInput)]

    class Input(ctypes.Structure):
        _fields_ = [("kind", wintypes.DWORD), ("data", InputData)]

    events = (Input * (2 * len(keys)))()
    for i, ((key, extended), released) in enumerate(
        [(key, False) for key in keys] + [(key, True) for key in reversed(keys)]
    ):
        events[i].kind = 1
        events[i].data.key = KeyInput(key, 0, int(extended) | (2 if released else 0), 0, 0)
    send = ctypes.WinDLL("user32", use_last_error=True).SendInput
    send.argtypes = [wintypes.UINT, ctypes.POINTER(Input), ctypes.c_int]
    send.restype = wintypes.UINT
    if send(len(events), events, ctypes.sizeof(Input)) != len(events):
        raise RuntimeError("Windows did not inject the complete dictation shortcut")


def find_output(audio, name):
    host_apis = audio.query_hostapis()
    candidates = [
        (index, item["name"]) for index, item in enumerate(audio.query_devices())
        if item["max_output_channels"] >= 2 and host_apis[item["hostapi"]]["name"] == "Windows WASAPI"
    ]
    if name is None:
        for _, label in candidates:
            print(label)
        return None
    matches = [index for index, label in candidates if label == name]
    if len(matches) != 1:
        raise ValueError("Select one WASAPI output by its exact name from --list-outputs")
    return matches[0]


def usb_tools():
    spec = importlib.util.spec_from_file_location("flash_usb", Path(__file__).with_name("flash-usb.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def capture(link, output, seconds):
    link.send(VOICE, [MIC_CONTROL, 1, seconds])
    deadline = time.monotonic() + seconds + 3
    stream = None
    sequence = 0
    missing = 0
    samples_written = 0
    fmt = CableFormat()
    try:
        while time.monotonic() < deadline:
            frame = link.recv(VOICE, 0.25)
            if not frame:
                continue
            if frame[0] == MIC_START and frame[2:] == bytes([1, 16, 20]):
                if stream is not None:
                    raise RuntimeError("Microphone started a new stream before the previous stream ended")
                stream, sequence = frame[1], 0
                continue
            if stream is None or len(frame) < 3 or frame[1] != stream:
                continue
            if frame[0] == MIC_END:
                if len(frame) < 4 or frame[3] not in (0, 2) or samples_written == 0:
                    raise RuntimeError("The deck microphone ended without a complete recording")
                return samples_written, missing
            if frame[0] != MIC_AUDIO:
                continue
            pcm = list(decode_audio(frame))
            gap = (frame[2] - sequence) % 256
            if gap > 16:
                raise RuntimeError("Too many consecutive audio reports were lost")
            if gap:
                output.write(fmt.convert([0] * (gap * len(pcm))))
                missing += gap
            output.write(fmt.convert(pcm))
            samples_written += len(pcm)
            sequence = (frame[2] + 1) % 256
        raise RuntimeError("Timed out waiting for the deck microphone")
    finally:
        link.send(VOICE, [MIC_CONTROL, 0, 0])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list-outputs", action="store_true")
    mode.add_argument("--output", help="Exact WASAPI playback name of the virtual audio cable")
    parser.add_argument("--hotkey", default="right-alt", help="Input method's toggle shortcut")
    parser.add_argument("--seconds", type=int, choices=range(1, 61), default=10, metavar="1–60")
    parser.add_argument("--countdown", type=int, default=5, metavar="SECONDS")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This bench tool requires Windows")
    if args.countdown < 0:
        parser.error("Countdown must be non-negative")
    import sounddevice

    if args.list_outputs:
        find_output(sounddevice, None)
        return
    keys = parse_hotkey(args.hotkey)
    device = find_output(sounddevice, args.output)
    running = subprocess.check_output(
        [
            "powershell.exe", "-NoProfile", "-Command",
            "Get-Process deckd -ErrorAction SilentlyContinue | "
            "Where-Object { -not $_.HasExited } | Select-Object -ExpandProperty Id",
        ],
        text=True,
    ).strip()
    if running:
        raise RuntimeError("Stop the OpenWalkieTalkie service before running this USB bench tool")
    usb = usb_tools()
    paths = usb.device_paths()
    if len(paths) != 1:
        raise RuntimeError(f"Connect exactly one deck by USB; found {len(paths)}")
    link = usb.Link(paths[0])
    try:
        link.send(VOICE, [USB_LISTEN, 1])
        info = link.recv(VOICE, 2)
        if not info or len(info) != 6 or info[0] != USB_INFO or not info[5] & 1:
            raise RuntimeError("The deck did not advertise a USB microphone")
        print(f"Focus the text field. Starting in {args.countdown} seconds.", flush=True)
        time.sleep(args.countdown)
        with sounddevice.RawOutputStream(
            device=device, samplerate=OUTPUT_RATE, channels=2, dtype="int16"
        ) as output:
            send_hotkey(keys)
            try:
                # Let the input method open its capture endpoint before speech starts.
                output.write(bytes(OUTPUT_RATE * 4 // 3))
                samples, missing = capture(link, output, args.seconds)
                output.write(bytes(OUTPUT_RATE * 4 // 5))
                output.stop()
            finally:
                send_hotkey(keys)
            print(f"Forwarded {samples / DECK_RATE:.2f}s of deck audio; {missing} lost reports.")
    finally:
        try:
            link.send(VOICE, [USB_LISTEN, 0])
        finally:
            link.close()


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError) as error:
        sys.exit(str(error))
