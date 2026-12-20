//! The microphone task: one stream per request, START, AUDIO every frame,
//! END. It only captures while a host is listening on some link (the mic
//! characteristic's subscription over BLE, LISTEN over the cable), binds
//! the stream to that link, and stops with it.
use core::sync::atomic::Ordering;
use embassy_time::{with_timeout, Duration, Instant};

use super::codec;
use super::pdm::{self, Pdm};
use super::policy::{Live, Owner};
use super::voice::{self, Frame, MicRequest, MIC, MIC_FRAMES};
use crate::link::Link;
use crate::logln;
use crate::ui::state::recording::Recording;

/// A frame's samples arrive every 20 ms at most; this long without one
/// means the PDM DMA has stopped.
const READ_TIMEOUT: Duration = Duration::from_millis(200);

#[embassy_executor::task]
pub async fn task(mut pdm: Pdm) {
    let mut stream: u8 = 0;
    loop {
        // A Stop with no stream live is nothing to do.
        let MicRequest::Start {
            mode,
            limit_s,
            host,
        } = MIC.receive().await
        else {
            continue;
        };
        let link = voice::audio_link();
        if link.is_none() && !local() {
            if mode == voice::RECORD_MODE {
                voice::record_state(Recording::NeedsApp);
            }
            logln!("voice: microphone requested but no host is listening");
            continue;
        }
        stream = stream.wrapping_add(1);
        capture(&mut pdm, stream, mode, limit_s, Owner { host }, link).await;
    }
}

/// Bench only: this capture records into RAM (`voice::bench`).
fn local() -> bool {
    #[cfg(feature = "audio-debug")]
    return voice::bench::LOCAL.load(Ordering::Acquire);
    #[cfg(not(feature = "audio-debug"))]
    false
}

async fn capture(
    pdm: &mut Pdm,
    stream: u8,
    mode: u8,
    limit_s: u8,
    mut owner: Owner,
    link: Option<Link>,
) {
    let recording = mode == voice::RECORD_MODE;
    let local = local();
    // A local capture has no link; the index is never used for it.
    let link = link.unwrap_or(Link::Ble);
    if !local && link == Link::Ble {
        voice::ACTIVITY.signal(());
    }
    voice::LOOPBACK.store(mode == codec::MIC_LOOPBACK, Ordering::Release);
    voice::CAPTURING.store(true, Ordering::Release);
    let started = Instant::now();
    let mut deadline = started + Duration::from_secs(u64::from(limit_s.max(1)));
    // START goes out before the DMA is armed: waiting on a full queue here
    // must not cost the ring.
    let mut budget = codec::RecordingBudget::new();
    if !local {
        let mut first = start(stream);
        if recording {
            first.bytes[0] = codec::RECORD_START;
            voice::ACK.store(0, Ordering::Release);
            voice::RECORD_KEY.store(
                (link.index() as u16) << 8 | u16::from(stream),
                Ordering::Release,
            );
        }
        push(link, first).await;
        if recording {
            for _ in 0..100 {
                if voice::ACK.load(Ordering::Acquire) != 0 || !voice::subscribed(link) {
                    break;
                }
                embassy_time::Timer::after_millis(20).await;
            }
            let ack = voice::ACK.load(Ordering::Acquire);
            if ack != codec::REC_READY {
                let mut end = [0u8; codec::RECORD_END_LEN];
                let n = codec::record_end_frame(stream, 0, codec::END_ERROR, 0, &mut end);
                if let Some(f) = Frame::new(&end[..n]) {
                    push(link, f).await;
                }
                voice::RECORD_KEY.store(u16::MAX, Ordering::Release);
                voice::CAPTURING.store(false, Ordering::Release);
                voice::record_state(match ack {
                    codec::REC_ERROR => Recording::Interrupted,
                    codec::REC_NO_SPACE => Recording::DiskFull,
                    _ => Recording::NeedsApp,
                });
                return;
            }
            budget = codec::RecordingBudget::new();
            voice::record_state(Recording::Active);
        }
    }
    let mut session = pdm.start().await;

    let mut state = codec::State::default();
    let mut seq: u8 = 0;
    // Samples captured for a recording, a dropped frame's too: END says how
    // long the WAV is once the host has filled the gaps with silence.
    let mut captured = 0u32;
    let mut lost_run = 0u8;
    let mut pcm = [0i16; codec::FRAME_SAMPLES];
    let (mut dropped, mut overruns) = (0u32, 0u32);
    let mut peak = 0i16;
    // Requests, the deadline and the subscription are looked at between
    // frames, never by cancelling a read halfway through a frame.
    let reason = loop {
        if let Ok(request) = MIC.try_receive() {
            if matches!(
                request,
                MicRequest::Start {
                    mode: voice::RECORD_MODE,
                    ..
                }
            ) {
                voice::record_state(Recording::Busy);
            } else if !recording {
                match owner.request(request) {
                    Live::End(reason) => break reason,
                    Live::Continue { extend_s: Some(s) } => {
                        deadline = Instant::now() + Duration::from_secs(u64::from(s));
                    }
                    Live::Continue { extend_s: None } => {}
                }
            }
        }
        if recording {
            let reason = budget.end_reason(
                voice::subscribed(link),
                voice::ACK.load(Ordering::Acquire),
                crate::control::now_ms().wrapping_sub(voice::ACK_MS.load(Ordering::Acquire)),
                voice::RECORD_STOP.load(Ordering::Acquire),
            );
            if let Some(reason) = reason {
                break reason;
            }
        } else if Instant::now() >= deadline {
            break codec::END_LIMIT;
        }
        if !local && !voice::subscribed(link) {
            break codec::END_ERROR;
        }
        let samples = if local {
            codec::FRAME_SAMPLES
        } else {
            voice::samples_per_frame(link).max(2)
        };
        let samples = if recording {
            budget.take(samples)
        } else {
            samples
        };
        match with_timeout(READ_TIMEOUT, session.read(&mut pcm[..samples])).await {
            Ok(Ok(())) => {
                let frame_peak = pcm[..samples]
                    .iter()
                    .fold(0i16, |p, s| p.max(s.saturating_abs()));
                peak = peak.max(frame_peak);
                // The PTT overlay's recording waveform follows this.
                crate::ui::meter::push(frame_peak as u16, crate::control::now_ms());
                #[cfg(feature = "audio-debug")]
                if local {
                    if voice::bench::record(&pcm[..samples]) {
                        break codec::END_LIMIT;
                    }
                    continue;
                }
                let mut bytes = [0u8; codec::MAX_FRAME];
                let n = codec::audio_frame(stream, seq, &mut state, &pcm[..samples], &mut bytes);
                if recording {
                    bytes[0] = codec::RECORD_AUDIO;
                    captured += samples as u32;
                }
                seq = seq.wrapping_add(1);
                // Never wait for the link here: the PDM ring would overrun.
                // A full queue means the link is too slow; the frame is lost
                // and the host hears the gap in `seq`. A recording survives
                // up to RECORD_MAX_GAP lost frames in a row.
                if let Some(frame) = Frame::new(&bytes[..n]) {
                    if MIC_FRAMES[link.index()].try_send(frame).is_err() {
                        dropped += 1;
                        lost_run = lost_run.saturating_add(1);
                        if recording && lost_run > codec::RECORD_MAX_GAP {
                            break codec::END_ERROR;
                        }
                    } else {
                        lost_run = 0;
                    }
                }
            }
            // The executor was held past the ring: the HAL ring has reset
            // itself and up to a ring's worth of samples is gone. Say so in
            // `seq` (in this stream's frames) and carry on; the press is
            // still held.
            Ok(Err(pdm::Error::Overrun)) => {
                overruns += 1;
                if recording {
                    break codec::END_ERROR;
                }
                seq = seq.wrapping_add((pdm::RING_SAMPLES / samples) as u8);
            }
            Err(_) => {
                logln!("voice: microphone DMA stalled");
                break codec::END_ERROR;
            }
        }
    };
    let mut end = [0u8; codec::RECORD_END_LEN];
    let n = if recording {
        codec::record_end_frame(stream, seq, reason, captured, &mut end)
    } else {
        codec::end_frame(stream, seq, reason, &mut end)
    };
    session.stop().await;
    if recording {
        voice::record_state(Recording::Saving);
    }
    if let Some(frame) = Frame::new(&end[..n]).filter(|_| !local) {
        push(link, frame).await;
    }
    #[cfg(feature = "audio-debug")]
    if local {
        voice::bench::finish();
    }
    if recording {
        // The host syncs the whole WAV before its final ACK.
        let wait = Duration::from_millis(u64::from(codec::record_save_wait_ms(captured)));
        let until = Instant::now() + wait;
        while voice::ACK.load(Ordering::Acquire) == codec::REC_READY
            && voice::subscribed(link)
            && Instant::now() < until
        {
            embassy_time::Timer::after_millis(20).await;
        }
        let ack = voice::ACK.load(Ordering::Acquire);
        voice::record_state(match ack {
            codec::REC_SAVED if matches!(reason, codec::END_RELEASE | codec::END_LIMIT) => {
                Recording::Saved
            }
            codec::REC_NO_SPACE => Recording::DiskFull,
            _ => Recording::Interrupted,
        });
        voice::RECORD_KEY.store(u16::MAX, Ordering::Release);
    }
    voice::CAPTURING.store(false, Ordering::Release);
    voice::LOOPBACK.store(false, Ordering::Release);
    logln!(
        "voice: microphone stream {} over {:?} ended (reason {}) after {} ms: {} frames, {} dropped, {} overruns, peak {}",
        stream,
        link,
        reason,
        started.elapsed().as_millis(),
        seq,
        dropped,
        overruns,
        peak
    );
}

fn start(stream: u8) -> Frame {
    let mut bytes = [0u8; 5];
    let n = codec::start_frame(stream, &mut bytes);
    Frame::new(&bytes[..n]).unwrap_or_else(|| unreachable!())
}

/// START and END must not be lost to a momentarily full queue, but must not
/// hang on a dead link either.
async fn push(link: Link, frame: Frame) {
    let _ = with_timeout(
        Duration::from_millis(200),
        MIC_FRAMES[link.index()].send(frame),
    )
    .await;
}
