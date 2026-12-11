use linemix_engine::{ChainShared, ChainSpec, ChainState};
use serde_json::json;
use std::time::{Duration, Instant};

/// Load a ten-second true-stereo WAV through the same mailbox as a live stream.
/// Its first tap sends each input to its own side at half level.
pub fn loaded() -> (ChainShared, ChainState) {
    let path = std::env::temp_dir().join(format!("linemix-convolution-test-{}.wav", std::process::id()));
    let rate = 48_000u32;
    let bytes = rate * 10 * 8;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(4u16.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 8).to_le_bytes());
    wav.extend(8u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());
    wav.extend([16384i16, 0, 0, 16384].into_iter().flat_map(i16::to_le_bytes));
    wav.resize(44 + bytes as usize - 8, 0);
    wav.extend([0i16, 8192, -8192, 0].into_iter().flat_map(i16::to_le_bytes));
    std::fs::write(&path, wav).unwrap();

    let spec: ChainSpec = serde_json::from_value(json!({ "slots": [{ "id": 1, "enabled": true, "effect": { "type": "convolve", "path": path, "auto_level": false } }] })).unwrap();
    let shared = ChainShared::new();
    shared.set(&spec);
    let mut state = ChainState::new(rate);
    state.prepare(&shared);
    let deadline = Instant::now() + Duration::from_secs(15);
    while state.latency() == 0 {
        assert!(Instant::now() < deadline, "the convolution WAV did not load");
        std::thread::sleep(Duration::from_millis(5));
        state.process(&shared, &mut []);
    }
    std::fs::remove_file(path).unwrap();
    (shared, state)
}
