//! Write every hotkey sound as WAV files into a folder, to listen to them
//! side by side: `cargo run --example cues -- <folder>`.

use std::io::Write;

fn main() {
    let Some(folder) = std::env::args().nth(1) else {
        eprintln!("usage: cues <folder>");
        std::process::exit(2);
    };
    for style in linemix_engine::CueStyle::ALL {
        for on in [true, false] {
            let Some(sound) = linemix_engine::cue_sound(style, on) else { continue };
            let name = format!("{folder}/{}-{}.wav", format!("{style:?}").to_lowercase(), if on { "on" } else { "off" });
            let pcm: Vec<u8> = sound.samples.iter().flat_map(|value| ((value.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
            let mut file = std::fs::File::create(&name).expect("create");
            let mut header = Vec::new();
            header.extend_from_slice(b"RIFF");
            header.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
            header.extend_from_slice(b"WAVEfmt ");
            header.extend_from_slice(&16u32.to_le_bytes());
            header.extend_from_slice(&1u16.to_le_bytes());
            header.extend_from_slice(&1u16.to_le_bytes());
            header.extend_from_slice(&sound.rate.to_le_bytes());
            header.extend_from_slice(&(sound.rate * 2).to_le_bytes());
            header.extend_from_slice(&2u16.to_le_bytes());
            header.extend_from_slice(&16u16.to_le_bytes());
            header.extend_from_slice(b"data");
            header.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
            file.write_all(&header).and_then(|()| file.write_all(&pcm)).expect("write");
            println!("{name}");
        }
    }
}
