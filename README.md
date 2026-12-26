<div align="center">

<img src="docs/images/banner.png" alt="OXO LineMix: an audio router for Windows" width="560">

An audio router for Windows: microphones, programs and devices into any outputs and virtual cables. Every line has its own volume, effects and hotkey.

**`EN`** · [`RU`](README.ru.md) · [`UKR`](README.uk.md)

[![release](https://img.shields.io/github/v/release/OXOPOHA-1/OXO-LineMix?style=flat-square&label=release&labelColor=16181b&color=a3e635&include_prereleases)](../../releases/latest)
[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-c3cbd2?style=flat-square&labelColor=16181b)](#-install)
[![Rust](https://img.shields.io/badge/made%20with-Rust-f5bb45?style=flat-square&labelColor=16181b)](#-build-from-source)
[![license](https://img.shields.io/badge/license-no%20resale-c3cbd2?style=flat-square&labelColor=16181b)](LICENSE)

<img src="docs/images/main-en.png" alt="The main window: sources on the left, processing in the middle, outputs on the right" width="880">

</div>

## ✦ What it does

- **Any source.** A microphone, a single program, or everything playing on a device.
- **Virtual cables.** Up to 16, up to 192 kHz and 24 bits. Other programs see them as an ordinary mic and speakers. A cable nothing uses puts no load on the system. Cables can stay in Windows after the program is closed.
- **Effects.** Noise suppression, EQ, Equaliser+ (EQ, gate, compressor and noise reduction on the spectrum in one), compressor, limiter, de-esser, gate, echo, reverb, voice and pitch changes (by a neural network too), autotune, a channel strip for the voice, a guitar amp, modulation, a synth (played by voice, guitar or a MIDI keyboard) and more, plus VST2/VST3 plugins.
- **Processing.** Sound is processed once and goes to several places at the same time. Switch between different versions of the processing with a key.
- **Soundboard.** Sounds on pads and keys straight into a line, five ways of playing. You choose who hears them: everyone and you, everyone but you, or only you.
- **Hotkeys.** For everything, including side mouse buttons. A key can be made LineMix-only: other programs will not receive it.
- **Last minutes.** A key saves what has just played on a chosen output to a file: 1 to 10 minutes.
- **Devices are not lost.** After a Windows or driver update, microphones and outputs are found again by themselves; two microphones of one model are not mixed up.
- **Profiles and settings files.** Switch profiles with a key. Settings, a profile or a preset save to a `.linemix` file for another computer.

<table>
<tr>
<td width="50%"><img src="docs/images/soundboard-en.png" alt="Soundboard"></td>
<td width="50%"><img src="docs/images/effects-en.png" alt="Equaliser"></td>
</tr>
</table>

## ↯ Install

Windows 10 (2004 or newer) or 11, 64-bit.

1. Download **`OXO-LineMix-Setup-1.0.7.exe`** from the [latest release](../../releases/latest) and run it.
2. Pick a folder. *Program Files* by default.
3. Install the cable driver now, or later from the **Cables** window.

> [!NOTE]
> The [usbip-win2](https://github.com/vadimgrn/usbip-win2) driver is free and signed by Microsoft. Only virtual cables need it. While it installs, USB devices drop out for a couple of seconds; sometimes Windows asks for a restart.

> [!NOTE]
> Windows may show SmartScreen because the installer is not code-signed: *More info → Run anyway*.

> [!NOTE]
> Once a day the program asks GitHub whether a newer version is out: one request with no personal data. It can be switched off in the settings, on the About page. An update downloaded from the program is checked against the SHA-256 that GitHub keeps for the file: the file arrived whole and is the one on GitHub. This is not an author's signature.

Without installing: `OXO-LineMix-1.0.7-portable.zip` from the same release. To remove: *Settings → Apps → OXO LineMix*.

## ⌁ Getting started

1. **+** above **Sources** → your mic, **+** above **Outputs** → your headphones.
2. Draw a line from the mic to the headphones.
3. Click the line: volume, effects, hotkey.
4. To send sound to another program: **Cables → New cable**, connect a line to it and pick the cable's mic in that program.

## ⁂ Build from source

Windows 10/11 x64, [Rust](https://rustup.rs) 1.95+ with MSVC.

```powershell
cargo build --release     # target\release\linemix.exe
.\tools\package.ps1       # installer and zip in dist\
```

## ⋆ Licence

[OXO LineMix License](LICENSE): anyone may use the program for any purpose and change and share its code; nobody may sell it or anything made from its code, changed versions stay open, and the author, **OXOPOHA**, is credited ([NOTICE](NOTICE)). The usbip-win2 driver is a separate program under [BSD](packaging/usbip-win2-LICENSE.txt). Third-party libraries are listed in [THIRD-PARTY.md](THIRD-PARTY.md).
