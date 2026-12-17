"""Tests for the Windows dictation USB bench tool."""

import importlib.util
from pathlib import Path
import unittest


SPEC = importlib.util.spec_from_file_location(
    "windows_input_mic", Path(__file__).resolve().parents[1] / "windows-input-mic.py"
)
bridge = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(bridge)


class FakeLink:
    def __init__(self, frames):
        self.frames = iter(frames)
        self.sent = []

    def send(self, channel, payload):
        self.sent.append((channel, payload))

    def recv(self, channel, timeout_s):
        return next(self.frames)


class FakeOutput:
    def __init__(self):
        self.buffers = []

    def write(self, data):
        self.buffers.append(data)


class WindowsInputMicTests(unittest.TestCase):
    def test_decoder_matches_firmware_reference(self):
        # The firmware codec's known_vector_matches_the_reference_algorithm vector.
        frame = bytes([2, 4, 0, 0, 0, 0, 0x70, 0x77, 0x0F])
        self.assertEqual(list(bridge.decode_audio(frame)), [0, 11, 41, 104, -32, -13])

    def test_output_format_is_stereo_and_preserves_frame_boundaries(self):
        fmt = bridge.CableFormat()
        separate = fmt.convert([0, 3]) + fmt.convert([6, 9])
        joined = bridge.CableFormat().convert([0, 3, 6, 9])
        self.assertEqual(separate, joined)
        self.assertEqual(len(joined), 4 * 3 * 2 * 2)
        self.assertEqual(joined[-4:], b"\x09\x00\x09\x00")

    def test_hotkeys_support_bare_right_alt_and_chords(self):
        self.assertEqual(bridge.parse_hotkey("Right-Alt"), [(0xA5, True)])
        self.assertEqual(bridge.parse_hotkey("shift+ctrl+f12"), [(0x10, False), (0x11, False), (0x7B, False)])
        for invalid in ("alt", "alt+alt+x", "ctrl+right-alt", "f25", ""):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                bridge.parse_hotkey(invalid)

    def test_stream_is_forwarded_and_stopped(self):
        link = FakeLink([
            bytes([1, 4, 1, 16, 20]),
            bytes([2, 4, 0, 0, 0, 0, 0x70]),
            bytes([2, 4, 2, 0, 0, 0, 0x70]),
            bytes([3, 4, 3, 2]),
        ])
        sink = FakeOutput()
        self.assertEqual(bridge.capture(link, sink, 5), (4, 1))
        self.assertEqual([len(buf) for buf in sink.buffers], [24, 24, 24])
        self.assertEqual(link.sent, [(7, [0x10, 1, 5]), (7, [0x10, 0, 0])])

    def test_capture_stops_even_if_audio_fails(self):
        link = FakeLink([bytes([1, 4, 1, 16, 20]), bytes([2, 4, 0, 0, 0, 255, 0])])
        with self.assertRaises(ValueError):
            bridge.capture(link, FakeOutput(), 5)
        self.assertEqual(link.sent[-1], (7, [0x10, 0, 0]))


if __name__ == "__main__":
    unittest.main()
