//! Accelerated deck frames through the normal BLE receive queue, disk worker and ACK path.
use deckd::ble::{codec, BleAudio, FakeDeck};
use std::io::{Read, Seek, SeekFrom};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn ack(deck: &FakeDeck, status: u8) -> u8 {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(frame) = deck.written(8).into_iter().next() {
            assert_eq!(frame, [codec::RECORD_ACK, 1, status]);
            return frame[2];
        }
        assert!(Instant::now() < until, "missing recording ACK {status}");
        std::thread::yield_now();
    }
}

fn start(deck: &FakeDeck) -> u8 {
    let mut first = [0u8; 5];
    codec::start_frame(1, &mut first);
    first[0] = codec::RECORD_START;
    deck.notify(&first);
    ack(deck, codec::REC_READY_24)
}

fn files(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.ok()?.path();
            p.to_str()?.ends_with(suffix).then_some(p)
        })
        .collect()
}

#[path = "recording_replay/routes.rs"]
mod routes;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|arg| arg == "--routes") {
        routes::run(Path::new(&args[2]));
        return;
    }
    let dir = Path::new(&args[1]);
    let hours = 24u32;
    fs::create_dir_all(dir).unwrap();
    assert!(files(dir, ".wav").is_empty() && files(dir, ".part").is_empty());
    // Simulate an older App writing its persisted selection before START.
    fs::write(dir.join("limit-hours"), "8").unwrap();
    let markers: Vec<Vec<i16>> = args[2..]
        .iter()
        .map(|p| {
            fs::read(p)
                .unwrap()
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect()
        })
        .collect();
    assert_eq!(markers.len(), 3);
    let (link, deck) = BleAudio::with_fake();
    link.enable_recordings(dir.to_owned());
    deck.attach(codec::MAX_FRAME, None);
    let ready = start(&deck);
    let mut budget = codec::RecordingBudget::new(ready);
    assert_eq!(budget.end_reason(true, ready, 0, false), None);
    assert_eq!(
        budget.end_reason(false, ready, 0, false),
        Some(codec::END_ERROR)
    );
    assert_eq!(
        budget.end_reason(true, codec::REC_ERROR, 0, false),
        Some(codec::END_ERROR)
    );
    assert_eq!(
        budget.end_reason(true, ready, 5001, false),
        Some(codec::END_ERROR)
    );
    assert_eq!(
        budget.end_reason(true, ready, 10, true),
        Some(codec::END_RELEASE)
    );
    let total = codec::recording_samples(ready);
    let rate = codec::RATE_HZ;
    let positions = [rate, total / 2 + rate, total - rate * 7];
    let mut offset = 0;
    let mut seq = 0u8;
    let mut frame = [0; codec::MAX_FRAME];
    let mut silent = [0; codec::MAX_FRAME];
    let full = codec::audio_frame(1, 0, &mut Default::default(), &[0; 320], &mut silent);
    silent[0] = codec::RECORD_AUDIO;
    let mut data = [0i16; 320];
    let mut state = codec::State::default();
    let mut checkpoints = 0;
    let before = Instant::now();
    while !budget.finished() {
        let n = budget.take(320);
        let chunk = positions.iter().zip(&markers).find(|(start, marker)| {
            offset + n as u32 > **start && offset < **start + marker.len() as u32
        });
        if let Some((start, marker)) = chunk {
            for (i, s) in data[..n].iter_mut().enumerate() {
                *s = (offset + i as u32)
                    .checked_sub(*start)
                    .and_then(|i| marker.get(i as usize))
                    .copied()
                    .unwrap_or(0);
            }
            let used = codec::audio_frame(1, seq, &mut state, &data[..n], &mut frame);
            frame[0] = codec::RECORD_AUDIO;
            deck.notify(&frame[..used]);
        } else {
            state = Default::default();
            silent[2] = seq;
            deck.notify(&silent[..full]);
        }
        seq = seq.wrapping_add(1);
        let new = offset + n as u32;
        if new / rate != offset / rate {
            ack(&deck, ready);
            checkpoints += 1;
        }
        if new == 8 * 3600 * rate {
            assert_eq!(budget.end_reason(true, codec::REC_READY, 0, false), None);
            println!("legacy limit-hours=8; startup ACK={ready}; still recording at {new} samples");
        }
        offset = new;
    }
    let mut end = [codec::RECORD_END, 1, seq, codec::END_LIMIT, 0, 0, 0, 0];
    end[3] = budget.end_reason(true, ready, 0, false).unwrap();
    end[4..].copy_from_slice(&offset.to_le_bytes());
    deck.notify(&end);
    ack(&deck, codec::REC_SAVED);
    let paths = files(dir, ".wav");
    assert_eq!(paths.len(), 1);
    let mut wav = fs::File::open(&paths[0]).unwrap();
    let expected = hours as u64 * 3600 * 16000;
    assert_eq!(u64::from(offset), expected);
    assert_eq!(wav.metadata().unwrap().len(), 44 + expected * 2);
    let mut header = [0; 44];
    wav.read_exact(&mut header).unwrap();
    assert_eq!(
        u64::from(u32::from_le_bytes(header[40..].try_into().unwrap())),
        expected * 2
    );
    for (pos, marker) in positions.iter().zip(markers) {
        wav.seek(SeekFrom::Start(44 + u64::from(*pos) * 2)).unwrap();
        let mut bytes = vec![0; marker.len() * 2];
        wav.read_exact(&mut bytes).unwrap();
        let mse = bytes
            .chunks_exact(2)
            .zip(&marker)
            .map(|(s, &v)| (f64::from(i16::from_le_bytes([s[0], s[1]])) - f64::from(v)).powi(2))
            .sum::<f64>()
            / marker.len() as f64;
        assert!(mse.sqrt() < 2000.0, "marker damaged {pos} {mse}");
    }
    println!("limit={hours}h samples={offset} seconds={checkpoints} bytes={} elapsed={:?} three markers matched",wav.metadata().unwrap().len(),before.elapsed());
    start(&deck);
    silent[2] = 0;
    deck.notify(&silent[..full]);
    deck.detach("test disconnect");
    let until = Instant::now() + Duration::from_secs(5);
    while files(dir, ".partial.wav").is_empty() {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    assert_eq!(
        fs::metadata(&files(dir, ".partial.wav")[0]).unwrap().len(),
        684
    );
    deck.attach(codec::MAX_FRAME, None);
    start(&deck);
    deck.notify(&silent[..full]);
    deck.notify(&[codec::RECORD_END, 1, 1, codec::END_RELEASE, 64, 1, 0, 0]);
    ack(&deck, codec::REC_SAVED);
    assert_eq!(files(dir, ".wav").len(), 3);
    assert!(
        link.mic_events().try_recv().is_err(),
        "recording leaked to PTT"
    );
    println!("disconnect partial=320 samples; reconnect and manual stop=320 samples; PTT events=0");
    start(&deck);
    silent[2] = 7;
    deck.notify(&silent[..full]);
    ack(&deck, codec::REC_ERROR);
    start(&deck);
    for i in 0..50 {
        silent[2] = i;
        deck.notify(&silent[..full]);
    }
    ack(&deck, ready);
    assert_eq!(files(dir, ".part").len(), 1);
    println!("sequence gap rejected; interrupted process after one-second flush");
    std::process::exit(0); // Deliberately bypass Drop. The next daemon repairs this WAV.
}
