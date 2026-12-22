//! Measures a plugged-in cable: plays test signals into its playback
//! endpoint, records them from its recording endpoint, and reports dropouts,
//! clock rate and latency. The latency that counts is the "real latency": by
//! the clock from when a sound was due at the playback device to when this
//! program had it back, without trusting the drivers' own timestamps (the
//! high-speed UAC2 driver's are several ms off).
//!
//! ```text
//! cargo run --release --example measure_cable -- "LineMix Cable 1" [seconds] [proaudio]
//! ```
//!
//! The signals are quiet and go only into the cable; nothing is audible
//! unless something else is routing the cable to speakers. `proaudio` plays
//! and records from "Pro Audio" threads, as audio programs do; without it a
//! busy machine makes this program itself late.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_DeviceInterface_FriendlyName;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE, EDataFlow, IAudioCaptureClient,
    IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture,
    eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};
use windows::core::{PCWSTR, w};

/// Burst period of the latency test.
const BURST_EVERY: Duration = Duration::from_millis(400);
const SINE_HZ: f64 = 1000.0;
const SINE_LEVEL: f32 = 0.1;
const BURST_LEVEL: f32 = 0.5;

fn find(flow: EDataFlow, adapter: &str) -> IMMDevice {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let collection = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).unwrap();
        for index in 0..collection.GetCount().unwrap() {
            let device = collection.Item(index).unwrap();
            let store = device.OpenPropertyStore(STGM_READ).unwrap();
            // Windows may number same-named devices ("2- Cable").
            if store.GetValue(&PKEY_DeviceInterface_FriendlyName).map(|v| v.to_string()).unwrap_or_default().ends_with(adapter) {
                return device;
            }
        }
    }
    panic!("no endpoint of '{adapter}' is plugged in");
}

struct Stream {
    client: IAudioClient,
    event: HANDLE,
    rate: u32,
    channels: usize,
    buffer: u32,
}

unsafe fn open(device: &IMMDevice) -> Stream {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).unwrap();
        let format: *mut WAVEFORMATEX = client.GetMixFormat().unwrap();
        let (rate, channels, bits) = ((*format).nSamplesPerSec, (*format).nChannels as usize, (*format).wBitsPerSample);
        assert_eq!(bits, 32, "expected the 32-bit float mix format");
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, format, None).unwrap();
        let event = CreateEventW(None, false, false, PCWSTR::null()).unwrap();
        client.SetEventHandle(event).unwrap();
        Stream { buffer: client.GetBufferSize().unwrap(), client, event, rate, channels }
    }
}

/// Performance-counter time in 100 ns units, the unit WASAPI timestamps use.
fn qpc_100ns() -> i64 {
    let (mut count, mut frequency) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    (count as i128 * 10_000_000 / frequency as i128) as i64
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let adapter = args.first().expect("usage: measure_cable <cable name> [seconds] [proaudio]").clone();
    let seconds: u64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(10);
    // Play and record from "Pro Audio" threads, as audio programs do. Without
    // it a busy machine makes this program itself late, and its own
    // dropouts are counted as the cable's.
    let pro_audio = args.get(2).is_some_and(|a| a == "proaudio");
    if pro_audio {
        enter_pro_audio();
        println!("playing and recording at Pro Audio priority");
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let playback = unsafe { open(&find(eRender, &adapter)) };
    let recording = unsafe { open(&find(eCapture, &adapter)) };
    println!(
        "playback {} Hz x{} (buffer {:.1} ms), recording {} Hz x{}",
        playback.rate,
        playback.channels,
        playback.buffer as f64 * 1000.0 / playback.rate as f64,
        recording.rate,
        recording.channels
    );

    let stop = Arc::new(AtomicBool::new(false));
    // When the most recent burst reaches the playback device, in 100 ns.
    let burst_due = Arc::new(AtomicI64::new(0));
    // false = sine (dropout test), true = bursts (latency test).
    let bursts = Arc::new(AtomicBool::new(false));
    let bursts_sent = Arc::new(AtomicU32::new(0));

    let player = std::thread::spawn({
        let (stop, burst_due, bursts, bursts_sent) = (stop.clone(), burst_due.clone(), bursts.clone(), bursts_sent.clone());
        let playback = SendStream(playback);
        move || unsafe {
            if pro_audio {
                enter_pro_audio();
            }
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let playback = playback;
            let stream = &playback.0;
            let render: IAudioRenderClient = stream.client.GetService().unwrap();
            stream.client.Start().unwrap();
            let step = std::f64::consts::TAU * SINE_HZ / stream.rate as f64;
            let mut phase = 0.0f64;
            let mut last_burst = Instant::now();
            let mut burst_left = 0usize;
            while !stop.load(Ordering::Relaxed) {
                WaitForSingleObject(stream.event, 200);
                let padding = stream.client.GetCurrentPadding().unwrap();
                let frames = stream.buffer - padding;
                if frames == 0 {
                    continue;
                }
                let data = render.GetBuffer(frames).unwrap() as *mut f32;
                let out = std::slice::from_raw_parts_mut(data, frames as usize * stream.channels);
                let burst_mode = bursts.load(Ordering::Relaxed);
                if burst_mode && burst_left == 0 && last_burst.elapsed() >= BURST_EVERY {
                    last_burst = Instant::now();
                    burst_left = stream.rate as usize / 200; // 5 ms of tone
                    // Everything already queued plays first.
                    let lead = padding as i64 * 10_000_000 / stream.rate as i64;
                    burst_due.store(qpc_100ns() + lead, Ordering::Release);
                    bursts_sent.fetch_add(1, Ordering::Relaxed);
                }
                for frame in out.chunks_exact_mut(stream.channels) {
                    let value = if burst_mode {
                        if burst_left > 0 {
                            burst_left -= 1;
                            phase += step;
                            phase.sin() as f32 * BURST_LEVEL
                        } else {
                            // Every burst starts on a rising zero crossing.
                            phase = 0.0;
                            0.0
                        }
                    } else {
                        phase += step;
                        phase.sin() as f32 * SINE_LEVEL
                    };
                    frame.fill(value);
                }
                render.ReleaseBuffer(frames, 0).unwrap();
            }
            let _ = stream.client.Stop();
        }
    });

    // Record on this thread.
    let capture: IAudioCaptureClient = unsafe { recording.client.GetService().unwrap() };
    unsafe { recording.client.Start().unwrap() };
    let coefficient = 2.0 * (std::f64::consts::TAU * SINE_HZ / recording.rate as f64).cos() as f32;
    let started = Instant::now();
    let sine_until = Duration::from_secs(seconds);
    let total = sine_until + Duration::from_secs(5);

    let (mut previous, mut before) = (0.0f32, 0.0f32);
    let mut signal_frames = 0u64; // frames since the sine first arrived
    let mut first_signal: Option<Instant> = None;
    let mut glitches = 0u32;
    let mut silent_run = 0u32;
    let mut dropouts = 0u32;
    let mut quiet_frames = 0u32;
    let mut latencies: Vec<f64> = Vec::new();
    // The same, but from when this program got the burst rather than from
    // the driver's timestamp of it: what an application actually waits,
    // whatever the driver believes about its own timing.
    let mut arrivals: Vec<f64> = Vec::new();
    let mut matched_burst = 0i64;
    let (mut burst_peak, mut burst_frames) = (0.0f32, 0u64);
    let mut sine_peak = 0.0f32;
    let mut events: Vec<String> = Vec::new();
    // Device timestamps of the first and the latest sine packet, for the clock rate.
    let mut span: Option<(u64, u64, u64)> = None; // (first position, latest position, frames before first)
    let mut span_frames = 0u64; // frames before the latest packet

    while started.elapsed() < total {
        let in_sine = started.elapsed() < sine_until;
        if !in_sine && !bursts.swap(true, Ordering::Relaxed) {
            // Let the sine drain out of the cable before listening for bursts.
            std::thread::sleep(Duration::from_millis(300));
            quiet_frames = 0;
        }
        unsafe { WaitForSingleObject(recording.event, 200) };
        loop {
            let (mut data, mut frames, mut flags, mut position) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
            unsafe {
                if capture.GetNextPacketSize().unwrap_or(0) == 0 {
                    break;
                }
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut position)).unwrap();
            }
            let received = qpc_100ns();
            let silent = flags & 2 != 0 || data.is_null();
            if in_sine && first_signal.is_some() {
                span = Some(match span {
                    None => (position, position, signal_frames),
                    Some((first, _, base)) => (first, position, base),
                });
                span_frames = signal_frames;
            }
            for index in 0..frames as usize {
                let sample = if silent { 0.0 } else { unsafe { *(data as *const f32).add(index * recording.channels) } };
                if in_sine {
                    if first_signal.is_none() && sample.abs() > SINE_LEVEL * 0.5 {
                        first_signal = Some(Instant::now());
                    }
                    if first_signal.is_some() {
                        signal_frames += 1;
                        // Skip the first moments while the stream settles.
                        if signal_frames > recording.rate as u64 / 5 {
                            // A sine obeys x[n] = 2cos(w)x[n-1] - x[n-2]; anything else is a glitch.
                            sine_peak = sine_peak.max(sample.abs());
                            if (sample - coefficient * previous + before).abs() > SINE_LEVEL * 0.2 {
                                glitches += 1;
                                if events.len() < 8 {
                                    events.push(format!("glitch at {:.3} s", signal_frames as f64 / recording.rate as f64));
                                }
                            }
                            if sample.abs() < 1e-5 {
                                silent_run += 1;
                                if silent_run == recording.rate / 2000 {
                                    dropouts += 1; // 0.5 ms of nothing
                                    if events.len() < 8 {
                                        events.push(format!("dropout at {:.3} s", signal_frames as f64 / recording.rate as f64));
                                    }
                                }
                            } else {
                                silent_run = 0;
                            }
                        }
                    }
                } else {
                    burst_peak = burst_peak.max(sample.abs());
                    burst_frames += 1;
                    // The onset: the first sample out of silence.
                    if sample.abs() >= BURST_LEVEL * 0.05 && quiet_frames > recording.rate / 20 {
                        let due = burst_due.load(Ordering::Acquire);
                        if due != 0 && due != matched_burst {
                            matched_burst = due;
                            let heard = position as i64 + index as i64 * 10_000_000 / recording.rate as i64;
                            latencies.push((heard - due) as f64 / 10_000.0);
                            arrivals.push((received - due) as f64 / 10_000.0);                        }
                    }
                    if sample.abs() < BURST_LEVEL * 0.05 {
                        quiet_frames += 1;
                    } else {
                        quiet_frames = 0;
                    }
                }
                before = previous;
                previous = sample;
            }
            unsafe { capture.ReleaseBuffer(frames).unwrap() };
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = player.join();
    unsafe {
        let _ = recording.client.Stop();
    }

    match first_signal {
        None => println!("sine: NOTHING came out of the cable"),
        Some(at) => {
            let listened = sine_until.saturating_sub(at.duration_since(started)).as_secs_f64();
            let rate = span
                .filter(|(first, latest, _)| latest > first)
                .map(|(first, latest, base)| (span_frames - base) as f64 * 10_000_000.0 / (latest - first) as f64)
                .unwrap_or(0.0);
            println!(
                "sine: {listened:.1} s heard, {glitches} glitches, {dropouts} dropouts, clock {rate:.2} Hz (nominal {}), level {:.4} (sent {SINE_LEVEL})",
                recording.rate, sine_peak
            );
            for event in &events {
                println!("  {event}");
            }
        }
    }
    println!(
        "bursts: {} sent, peak {burst_peak:.3} over {:.1} s recorded",
        bursts_sent.load(Ordering::Relaxed),
        burst_frames as f64 / recording.rate as f64
    );
    if latencies.is_empty() {
        println!("latency: no bursts detected");
    } else {
        latencies.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "latency as the drivers' timestamps claim it (unreliable; see real latency): min {:.1} ms, median {:.1} ms, max {:.1} ms over {} bursts",
            latencies[0],
            latencies[latencies.len() / 2],
            latencies[latencies.len() - 1],
            latencies.len()
        );
        arrivals.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "real latency, by the clock (sound due at the playback device -> recorded and in this program's hands): min {:.1} ms, median {:.1} ms, max {:.1} ms",
            arrivals[0],
            arrivals[arrivals.len() / 2],
            arrivals[arrivals.len() - 1]
        );
    }
}

/// WASAPI interfaces are free-threaded in the multithreaded apartment.
struct SendStream(Stream);

/// Put the calling thread in the multimedia scheduler's "Pro Audio" class
/// for the rest of its life.
fn enter_pro_audio() {
    let mut task_index = 0u32;
    if unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) }.is_err() {
        println!("could not enter Pro Audio priority");
    }
}
unsafe impl Send for SendStream {}
