use super::*;

/// A row of segments naming `choices`; the one `value` is lit.
fn choice_row<T: Copy + PartialEq>(ui: &mut Ui, label: &str, value: &mut T, choices: &[T], names: &[&str]) {
    let selected = choices.iter().position(|choice| choice == value).unwrap_or(usize::MAX);
    if let Some(chosen) = choice_param(ui, label, "", names, selected) {
        *value = choices[chosen];
    }
}

/// The voice synth, laid out the same whatever is chosen: the mode, the
/// sounds of that mode, the few settings most often turned, and the rest
/// folded away.
pub(super) fn voice_synth_panel(ui: &mut Ui, app: &mut App, accent: Color32, s: &Strings, spec: &mut VoiceSynthSpec, on: bool) {
    *spec = spec.sanitised();
    choice_row(ui, s.modulation_mode, &mut spec.mode, &[VoiceSynthMode::Follower, VoiceSynthMode::Vocoder], &s.voice_synth_modes);

    // The sounds of the mode chosen (choosing one never moves to the
    // other mode).
    widgets::section(ui, s.fx_presets);
    let (active, mode) = (spec.preset(), spec.mode);
    ui.horizontal_wrapped(|ui| {
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (preset, name) in VoiceSynthPreset::ALL.into_iter().zip(s.voice_synth_presets).filter(|(preset, _)| preset.mode() == mode) {
            if widgets::choice_chip(ui, name, active == Some(preset)).clicked() {
                preset.apply_to(spec);
            }
        }
    });
    ui.add_space(4.0);

    let slider = |ui: &mut Ui, label, value: &mut f32, reset, range, scale, unit: &str| {
        let text = match scale {
            Scale::Percent(_) if *value <= 0.0 => s.off.to_owned(),
            Scale::Percent(_) => format!("{:.0}%", *value * 100.0),
            _ if unit.is_empty() => format!("{value:.0}"),
            _ if unit == s.ms => milliseconds(*value, s),
            _ if unit == s.hz && *value <= 0.0 => s.off.to_owned(),
            _ if unit == s.hz && *value < 20.0 => format!("{value:.1} {unit}"),
            _ if unit == s.hz => hertz(*value, s),
            _ if unit == s.synth_cents => format!("{value:.0} {unit}"),
            _ => format!("{value:.1} {unit}"),
        };
        param(ui, accent, label, value, reset, range, scale, &text);
    };
    let default = VoiceSynthSpec::default();
    let percent = Scale::Percent(0.01);
    let unit = VoiceSynthSpec::UNIT;
    match spec.mode {
        VoiceSynthMode::Follower => {
            let (f, d) = (&mut spec.follower, default.follower);
            choice_row(ui, s.synth_source, &mut f.source, &[NoteSource::Sound, NoteSource::Midi], &[s.synth_source_sound, s.synth_source_midi]);
            if f.source == NoteSource::Midi {
                let inputs = linemix_engine::midi::inputs();
                // Keyboards are held only while a synth that is on plays from
                // them: switched off, "none found" would be said of one
                // lying plugged in.
                let text = match (inputs.is_empty(), on) {
                    (false, _) => format!("{} {}", s.synth_midi_found, inputs.join(", ")),
                    (true, true) => s.synth_midi_none.to_owned(),
                    (true, false) => s.synth_midi_off.to_owned(),
                };
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(egui::RichText::new(text).font(theme::text(11.5)).color(theme::col().text_dim)).wrap());
                });
            }
            choice_row(ui, s.synth_wave, &mut f.wave, &[SynthWave::Saw, SynthWave::Square, SynthWave::Triangle], &s.synth_waves);
            choice_row(ui, s.synth_snap, &mut f.snap, &[false, true], &[s.fit_off, s.amp_pedal_on]);
            slider(ui, s.synth_octave, &mut f.octave, d.octave, VoiceSynthSpec::OCTAVE, Scale::Linear(1.0), "");
            slider(ui, s.synth_cutoff, &mut f.cutoff_hz, d.cutoff_hz, VoiceSynthSpec::CUTOFF_HZ, Scale::Log, s.hz);
            slider(ui, s.amp_resonance, &mut f.resonance, d.resonance, unit, percent, "");
            slider(ui, s.synth_wobble_rate, &mut f.wobble_hz, d.wobble_hz, VoiceSynthSpec::WOBBLE_HZ, Scale::Linear(0.1), s.hz);
            slider(ui, s.synth_wobble, &mut f.wobble, d.wobble, unit, percent, "");
            // Always there, wobble or none: a row that came and went with
            // the slider above it made the window jump.
            choice_row(ui, s.synth_wobble_follow, &mut f.wobble_follow, &[WobbleFollow::Off, WobbleFollow::Loudness, WobbleFollow::Pitch], &s.synth_wobble_follows);
            slider(ui, s.synth_drive, &mut f.drive, d.drive, unit, percent, "");
            slider(ui, s.modulation_mix, &mut f.mix, d.mix, unit, percent, "");
            if fold(ui, s.strip_fine, &mut app.synth_fine) {
                slider(ui, s.synth_voices, &mut f.voices, d.voices, VoiceSynthSpec::VOICES, Scale::Linear(1.0), "");
                slider(ui, s.synth_detune, &mut f.detune_cents, d.detune_cents, VoiceSynthSpec::DETUNE_CENTS, Scale::Linear(0.1), s.synth_cents);
                slider(ui, s.synth_sub, &mut f.sub, d.sub, unit, percent, "");
                slider(ui, s.synth_layer, &mut f.layer, d.layer, unit, percent, "");
                slider(ui, s.synth_glide, &mut f.glide_ms, d.glide_ms, VoiceSynthSpec::GLIDE_MS, Scale::Linear(1.0), s.ms);
                slider(ui, s.synth_envelope, &mut f.envelope, d.envelope, unit, percent, "");
                slider(ui, s.synth_attack, &mut f.attack_ms, d.attack_ms, VoiceSynthSpec::ATTACK_MS, Scale::Log, s.ms);
                slider(ui, s.synth_release, &mut f.release_ms, d.release_ms, VoiceSynthSpec::RELEASE_MS, Scale::Log, s.ms);
            }
        }
        VoiceSynthMode::Vocoder => {
            let (v, d) = (&mut spec.vocoder, default.vocoder);
            choice_row(ui, s.vocoder_carrier, &mut v.carrier, &[VocoderCarrier::VoicePitch, VocoderCarrier::Chord, VocoderCarrier::Noise], &s.vocoder_carriers);
            if v.carrier == VocoderCarrier::Chord {
                let root = v.root.round().clamp(0.0, 11.0) as usize;
                if let Some(chosen) = select_param(ui, s.vocoder_root, &s.tune_notes, root) {
                    v.root = chosen as f32;
                }
                choice_row(ui, "", &mut v.minor, &[false, true], &[s.tune_major, s.tune_minor]);
            }
            slider(ui, s.synth_octave, &mut v.octave, d.octave, VoiceSynthSpec::OCTAVE, Scale::Linear(1.0), "");
            slider(ui, s.vocoder_sharpness, &mut v.sharpness, d.sharpness, unit, percent, "");
            slider(ui, s.vocoder_consonants, &mut v.consonants, d.consonants, unit, percent, "");
            slider(ui, s.vocoder_brightness, &mut v.brightness, d.brightness, unit, percent, "");
            slider(ui, s.synth_drive, &mut v.drive, d.drive, unit, percent, "");
            slider(ui, s.modulation_mix, &mut v.mix, d.mix, unit, percent, "");
            if fold(ui, s.strip_fine, &mut app.synth_fine) {
                slider(ui, s.vocoder_layer, &mut v.layer, d.layer, unit, percent, "");
            }
        }
    }
}
