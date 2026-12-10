//! Timed regression through the BLE notification and USB channel-7 adapters.
//! Use a new directory. No hardware, microphone or network is opened.
use deckd::ble::{codec, BleAudio, FakeDeck, UsbPort};
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

const STREAM: u8 = 3;
const START: [u8; 5] = [codec::RECORD_START, STREAM, 1, 16, 20];

fn report(frame: &[u8]) -> [u8; 64] {
    let mut r = [0; 64];
    codec::report(frame, &mut r).unwrap();
    r
}

fn end(seq: u8, samples: u32) -> [u8; 8] {
    let mut frame = [
        codec::RECORD_END,
        STREAM,
        seq,
        codec::END_RELEASE,
        0,
        0,
        0,
        0,
    ];
    frame[4..].copy_from_slice(&samples.to_le_bytes());
    frame
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for disk worker or transport"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn ble_ack(ble: &FakeDeck, status: u8) {
    wait_for(|| {
        let Some(frame) = ble.written(1).pop() else {
            return false;
        };
        assert_eq!(frame, [codec::RECORD_ACK, STREAM, status]);
        true
    });
}

fn usb_ack(usb: &mut UsbPort, status: u8) {
    wait_for(|| {
        let Some(r) = usb.next_report(Instant::now()) else {
            return false;
        };
        assert_eq!(
            codec::report_frame(&r).unwrap(),
            [codec::RECORD_ACK, STREAM, status]
        );
        true
    });
}

fn attach(usb: &mut UsbPort) {
    usb.attach(Some("route-test"));
    let r = usb.next_report(Instant::now()).unwrap();
    assert_eq!(codec::report_frame(&r).unwrap(), [codec::KIND_LISTEN, 1]);
    assert!(usb.on_report(&report(&[codec::KIND_INFO, 1, 1, 16, 20, 3])));
    assert!(usb.is_active());
}

// Each frame carries a distinctive non-silent pattern. Build the expected PCM
// separately from the disk writer, using the codec state carried in the frame.
fn tone(seq: u8, count: usize, expected: &mut Vec<u8>) -> Vec<u8> {
    let pcm: Vec<i16> = (0..count)
        .map(|i| {
            if (i + usize::from(seq)) % 23 < 11 {
                11700
            } else {
                -11700
            }
        })
        .collect();
    let mut f = [0; codec::MAX_FRAME];
    let n = codec::audio_frame(STREAM, seq, &mut Default::default(), &pcm, &mut f);
    let codec::Frame::Audio {
        mut state, data, ..
    } = codec::parse(&f[..n])
    else {
        panic!("audio codec")
    };
    let mut decoded = vec![0i16; count];
    assert_eq!(codec::decode(&mut state, data, &mut decoded), count);
    expected.extend(decoded.into_iter().flat_map(i16::to_le_bytes));
    f[0] = codec::RECORD_AUDIO;
    f[..n].to_vec()
}

fn check_wav(dir: &Path, partial: bool, expected: &[u8]) {
    let mut matches = Vec::new();
    wait_for(|| {
        matches = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "wav")
                    && p.to_string_lossy().ends_with(".partial.wav") == partial
                    && p.metadata().unwrap().len() == 44 + expected.len() as u64
            })
            .collect();
        !matches.is_empty()
    });
    assert_eq!(matches.len(), 1);
    let wav = fs::read(&matches[0]).unwrap();
    assert_eq!(&wav[40..44], (expected.len() as u32).to_le_bytes());
    assert!(wav[44..] == *expected, "decoded PCM differs");
}

fn timed_switch(dir: &Path) {
    let (link, ble) = BleAudio::with_fake();
    link.enable_recordings(dir.to_owned());
    let mut usb = link.usb_port();
    ble.attach(codec::MAX_FRAME, None);
    ble.notify(&START);
    ble_ack(&ble, codec::REC_READY_24);
    attach(&mut usb);
    let mut expected = Vec::new();
    let started = Instant::now();
    let mut last = started;
    let mut worst = Duration::ZERO;
    let mut budget = codec::RecordingBudget::new(codec::REC_READY_24);
    let mut checkpoints = 0;
    for i in 0..600 {
        let n = budget.take(320);
        assert_eq!(
            budget.end_reason(
                true,
                codec::REC_READY_24,
                last.elapsed().as_millis() as u32,
                false
            ),
            None
        );
        ble.notify(&tone(i as u8, n, &mut expected));
        if (i + 1) % 50 == 0 {
            wait_for(|| link.stats().queued == 1);
            assert!(!usb.is_due());
            assert!(usb.next_report(Instant::now()).is_none());
            if i == 599 {
                // Leave a confirmed write queued while the non-owner detaches
                // and becomes preferred again. It must still leave over BLE.
                usb.detach(None);
                attach(&mut usb);
            }
            ble_ack(&ble, codec::REC_READY_24);
            worst = worst.max(last.elapsed());
            last = Instant::now();
            checkpoints += 1;
        }
        thread::sleep(
            (started + Duration::from_millis((i + 1) * 20))
                .saturating_duration_since(Instant::now()),
        );
    }
    assert!(started.elapsed() >= Duration::from_secs(12) && worst < Duration::from_secs(5));
    assert_eq!(
        budget.end_reason(true, codec::REC_READY_24, 0, true),
        Some(codec::END_RELEASE)
    );
    ble.notify(&end(600u16 as u8, 192000));
    ble_ack(&ble, codec::REC_SAVED);
    assert!(usb.next_report(Instant::now()).is_none());
    assert!(link.mic_events().is_empty());
    check_wav(dir, false, &expected);
    println!("BLE + USB: {} ms, {checkpoints} BLE checkpoints, max gap {} ms, USB ACKs=0, BLE SAVED, 192000 audible samples byte-identical, PTT=0",started.elapsed().as_millis(),worst.as_millis());
}

fn owners_and_disconnect(dir: &Path) {
    let (link, ble) = BleAudio::with_fake();
    link.enable_recordings(dir.to_owned());
    let mut usb = link.usb_port();
    attach(&mut usb);
    ble.attach(codec::MAX_FRAME, None);
    // Both ports use the same 8-bit stream ID.
    ble.notify(&START);
    usb.on_report(&report(&START));
    ble_ack(&ble, codec::REC_READY_24);
    usb_ack(&mut usb, codec::REC_READY_24);
    let mut from_ble = Vec::new();
    let mut from_usb = Vec::new();
    ble.notify(&tone(0, 320, &mut from_ble));
    usb.on_report(&report(&tone(0, 110, &mut from_usb)));
    ble.notify(&end(1, 319)); // Wrong total on the non-preferred port.
    ble_ack(&ble, codec::REC_ERROR);
    assert!(usb.next_report(Instant::now()).is_none());
    check_wav(dir, true, &from_ble);
    ble.notify(&START);
    wait_for(|| link.stats().queued == 1); // an undrained READY on the original connection
    let mut lost = Vec::new();
    for seq in 0..4 {
        ble.notify(&tone(seq, 320, &mut lost));
    }
    ble.detach("original connection lost");
    ble.attach(codec::MAX_FRAME, None);
    check_wav(dir, true, &lost);
    assert!(
        ble.written(8).is_empty(),
        "stale ACK leaked into new BLE connection"
    );
    usb.on_report(&report(&end(1, 110)));
    usb_ack(&mut usb, codec::REC_SAVED);
    check_wav(dir, false, &from_usb);
    assert!(link.mic_events().is_empty());
    println!("Concurrent identical IDs: READY on each owner; BLE ERROR + 320-sample partial; BLE loss + 1280-sample partial; stale ACKs=0; USB SAVED + 110-sample WAV; all PCM matched");
}

// Channel 7 without BLE, followed by loss of an active cable while BLE is ready.
fn usb_disconnect(dir: &Path) {
    let (link, ble) = BleAudio::with_fake();
    link.enable_recordings(dir.to_owned());
    let mut usb = link.usb_port();
    attach(&mut usb);
    usb.on_report(&report(&START));
    usb_ack(&mut usb, codec::REC_READY_24);
    let mut complete = Vec::new();
    usb.on_report(&report(&tone(0, 110, &mut complete)));
    usb.on_report(&report(&end(1, 110)));
    usb_ack(&mut usb, codec::REC_SAVED);
    check_wav(dir, false, &complete);

    usb.on_report(&report(&START));
    usb_ack(&mut usb, codec::REC_READY_24);
    ble.attach(codec::MAX_FRAME, None);
    let mut partial = Vec::new();
    for seq in 0..5 {
        usb.on_report(&report(&tone(seq, 110, &mut partial)));
    }
    usb.detach(None);
    check_wav(dir, true, &partial);
    assert!(ble.written(8).is_empty());
    println!("USB-only READY/SAVED: 110 samples; USB detached with BLE still ready: 550-sample partial; wrong-port ACKs=0; all PCM matched");
}

pub fn run(dir: &Path) {
    fs::create_dir(dir).expect("select a fresh local test directory");
    timed_switch(&dir.join("timed"));
    owners_and_disconnect(&dir.join("owners"));
    usb_disconnect(&dir.join("usb"));
}
