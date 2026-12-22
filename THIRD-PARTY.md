# Third-party components

OXO LineMix is under the OXO LineMix License (see [LICENSE](LICENSE) and [NOTICE](NOTICE)). It uses the
following libraries, each under its own licence.

## Fonts

The interface uses the fonts that come with Windows (Segoe UI, Segoe UI Variable, Segoe Fluent Icons /
Segoe MDL2 Assets); they are not bundled. As a fallback the program contains the default fonts of egui
(`epaint_default_fonts`: Ubuntu Light under the Ubuntu Font Licence 1.0, Hack under MIT, Noto Emoji and
Emoji Icon Font under the SIL Open Font License 1.1).

## Carried by the installer

Virtual cables use the [usbip-win2](https://github.com/vadimgrn/usbip-win2) driver by Vadym Hrynchyshyn,
BSD 2-Clause License; the driver is signed by Microsoft. The installer carries its official signed installer unchanged and runs it
only if the user agrees; the licence text is in [packaging/usbip-win2-LICENSE.txt](packaging/usbip-win2-LICENSE.txt)
and is installed next to the program. LineMix itself only runs the driver's command-line client.

## The network voice

"Voice and pitch" can make a voice anew with a neural network. The network is
[LLVC](https://github.com/KoeAI/LLVC) by Koe AI (Konstantine Sadov, Matthew Hutter, Asara Near, *Low-latency
Real-time Voice Conversion on CPU*, 2023, [arXiv:2311.00873](https://arxiv.org/abs/2311.00873)). The program
contains its published weights (the `llvc_nc` checkpoint), rounded to 16 bits, and runs them with code of its
own, written after LLVC's. LLVC's code and weights are under the MIT License:

```
MIT License

Copyright (c) 2023 Koe AI

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

LLVC was trained on [LibriSpeech](https://www.openslr.org/12), a corpus of read speech prepared by Vassil
Panayotov with the assistance of Daniel Povey (V. Panayotov, G. Chen, D. Povey, S. Khudanpur, *LibriSpeech: an
ASR corpus based on public domain audio books*, ICASSP 2015), under the
[Creative Commons Attribution 4.0 International License](https://creativecommons.org/licenses/by/4.0/). The
voice the network speaks with is that of LibriSpeech's speaker 8312; the recordings were converted to it by
LLVC's authors. No recording of the corpus is in the program.

## Rust libraries

| Crate | Version | Licence |
|---|---|---|
| accesskit | 0.25.2 | MIT OR Apache-2.0 |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| ahash | 0.8.15 | MIT OR Apache-2.0 |
| arrayvec | 0.7.9 | MIT OR Apache-2.0 |
| bitflags | 2.13.2 | MIT OR Apache-2.0 |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT |
| bytemuck_derive | 1.12.1 | Zlib OR Apache-2.0 OR MIT |
| byteorder-lite | 0.1.0 | Unlicense OR MIT |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 |
| color | 0.3.3 | Apache-2.0 OR MIT |
| crc32fast | 1.5.6 | MIT OR Apache-2.0 |
| crossbeam-channel | 0.5.17 | MIT OR Apache-2.0 |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 |
| cursor-icon | 1.2.0 | MIT OR Apache-2.0 OR Zlib |
| document-features | 0.2.12 | MIT OR Apache-2.0 |
| dpi | 0.1.2 | Apache-2.0 AND MIT |
| ecolor | 0.38.0 | MIT OR Apache-2.0 |
| eframe | 0.38.0 | MIT OR Apache-2.0 |
| egui | 0.38.0 | MIT OR Apache-2.0 |
| egui-winit | 0.38.0 | MIT OR Apache-2.0 |
| egui_glow | 0.38.0 | MIT OR Apache-2.0 |
| either | 1.19.0 | MIT OR Apache-2.0 |
| emath | 0.38.0 | MIT OR Apache-2.0 |
| epaint | 0.38.0 | MIT OR Apache-2.0 |
| epaint_default_fonts | 0.38.0 | (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0 |
| euclid | 0.22.14 | MIT OR Apache-2.0 |
| fdeflate | 0.3.7 | MIT OR Apache-2.0 |
| fearless_simd | 1.3.0 | Apache-2.0 OR MIT |
| fearless_simd_macros | 0.1.0 | Apache-2.0 OR MIT |
| flate2 | 1.1.11 | MIT OR Apache-2.0 |
| foldhash | 0.2.0 | Zlib |
| font-types | 0.12.7 | MIT OR Apache-2.0 |
| glifo | 0.5.0 | Apache-2.0 OR MIT |
| glow | 0.17.0 | MIT OR Apache-2.0 OR Zlib |
| glutin | 0.32.3 | Apache-2.0 |
| glutin-winit | 0.5.0 | MIT |
| glutin_egl_sys | 0.7.1 | Apache-2.0 |
| glutin_wgl_sys | 0.6.1 | Apache-2.0 |
| guillotiere | 0.7.0 | MIT/Apache-2.0 |
| harfrust | 0.15.0 | MIT |
| hashbrown | 0.17.2 | MIT OR Apache-2.0 |
| image | 0.25.10 | MIT OR Apache-2.0 |
| itertools | 0.15.0 | MIT OR Apache-2.0 |
| itoa | 1.0.19 | MIT OR Apache-2.0 |
| kurbo | 0.13.1 | Apache-2.0 OR MIT |
| libloading | 0.8.9 | ISC |
| linebender_resource_handle | 0.1.1 | Apache-2.0 OR MIT |
| litrs | 1.1.0 | MIT OR Apache-2.0 |
| lock_api | 0.4.14 | MIT OR Apache-2.0 |
| lock_api | 0.5.0 | MIT OR Apache-2.0 |
| log | 0.4.35 | MIT OR Apache-2.0 |
| memchr | 2.8.3 | Unlicense OR MIT |
| miniz_oxide | 0.8.9 | MIT OR Zlib OR Apache-2.0 |
| miniz_oxide | 0.9.1 | MIT OR Zlib OR Apache-2.0 |
| moxcms | 0.8.1 | BSD-3-Clause OR Apache-2.0 |
| nohash-hasher | 0.2.0 | Apache-2.0 OR MIT |
| num-complex | 0.4.6 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 |
| parking_lot | 0.13.0 | MIT OR Apache-2.0 |
| parking_lot_core | 0.10.0 | MIT OR Apache-2.0 |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 |
| peniko | 0.6.1 | Apache-2.0 OR MIT |
| pin-project-lite | 0.2.19 | Apache-2.0 OR MIT |
| png | 0.18.1 | MIT OR Apache-2.0 |
| polycool | 0.4.0 | MIT OR Apache-2.0 |
| primal-check | 0.3.4 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| profiling | 1.0.18 | MIT OR Apache-2.0 |
| pxfm | 0.1.30 | BSD-3-Clause OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| raw-window-handle | 0.6.2 | MIT OR Apache-2.0 OR Zlib |
| read-fonts | 0.46.0 | MIT OR Apache-2.0 |
| realfft | 3.5.1 | MIT |
| rtrb | 0.4.1 | MIT OR Apache-2.0 |
| rustfft | 6.4.1 | MIT OR Apache-2.0 |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 |
| self_cell | 1.3.0 | Apache-2.0 OR GPL-2.0-only |
| serde | 1.0.229 | MIT OR Apache-2.0 |
| serde_core | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive | 1.0.229 | MIT OR Apache-2.0 |
| serde_json | 1.0.154 | MIT OR Apache-2.0 |
| simd-adler32 | 0.3.10 | MIT |
| skrifa | 0.49.0 | MIT OR Apache-2.0 |
| smallvec | 1.16.6 | MIT OR Apache-2.0 |
| smol_str | 0.2.2 | MIT OR Apache-2.0 |
| stable_deref_trait | 1.2.1 | MIT OR Apache-2.0 |
| static_assertions | 1.1.0 | MIT OR Apache-2.0 |
| strength_reduce | 0.2.4 | MIT OR Apache-2.0 |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.10 | MIT OR Apache-2.0 |
| synstructure | 0.14.0 | MIT |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| tracing | 0.1.44 | MIT |
| tracing-core | 0.1.36 | MIT |
| transpose | 0.2.3 | MIT OR Apache-2.0 |
| unicode-general-category | 1.1.0 | Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-properties | 0.1.5 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-segmentation | 1.13.3 | MIT OR Apache-2.0 |
| uuid | 1.29.3 | Apache-2.0 OR MIT |
| vello_common | 0.4.0 | Apache-2.0 OR MIT |
| vello_cpu | 0.4.0 | Apache-2.0 OR MIT |
| web-time | 1.1.0 | MIT OR Apache-2.0 |
| windows | 0.101.0 | MIT OR Apache-2.0 |
| windows-collections | 0.101.0 | MIT OR Apache-2.0 |
| windows-core | 0.101.0 | MIT OR Apache-2.0 |
| windows-future | 0.101.0 | MIT OR Apache-2.0 |
| windows-implement | 0.101.0 | MIT OR Apache-2.0 |
| windows-interface | 0.101.0 | MIT OR Apache-2.0 |
| windows-link | 0.101.0 | MIT OR Apache-2.0 |
| windows-link | 0.2.1 | MIT OR Apache-2.0 |
| windows-numerics | 0.101.0 | MIT OR Apache-2.0 |
| windows-reference | 0.101.0 | MIT OR Apache-2.0 |
| windows-result | 0.101.0 | MIT OR Apache-2.0 |
| windows-strings | 0.101.0 | MIT OR Apache-2.0 |
| windows-sys | 0.52.0 | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 |
| windows-threading | 0.101.0 | MIT OR Apache-2.0 |
| windows-time | 0.101.0 | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| winit | 0.30.13 | Apache-2.0 |
| yoke | 0.8.4 | Unicode-3.0 |
| yoke-derive | 0.8.4 | Unicode-3.0 |
| zerocopy | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerofrom | 0.1.8 | Unicode-3.0 |
| zerofrom-derive | 0.1.8 | Unicode-3.0 |
| zlib-rs | 0.6.9 | Zlib |
| zmij | 1.0.23 | MIT |
