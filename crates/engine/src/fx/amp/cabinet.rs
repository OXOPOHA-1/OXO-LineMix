//! The open and closed boxes use the Thiele–Small low-frequency response. The
//! open back also loses bass through cancellation around the baffle. The cone
//! dip, breakup peak and high-frequency roll-off depend on microphone position.
//! Three further cabinets use measured filter fits and feed their speaker
//! impedance back to the power stage.

use super::biquad::{Biquad, BiquadKind};
use super::power::Speaker;
use serde::{Deserialize, Serialize};

/// A speaker's small-signal parameters and a box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CabinetParts {
    pub fs: f64,
    pub qts: f64,
    /// one driver's Vas (m^3)
    pub vas: f64,
    pub drivers: f64,
    /// box volume (m^3); 0 = open back
    pub vb: f64,
    /// open back: the path around the baffle (m)
    pub path: f64,
    pub dip_hz: f64,
    pub dip_db: f64,
    pub breakup_hz: f64,
    pub breakup_db: f64,
    pub top_hz: f64,
}

impl CabinetParts {
    /// (f_c, Q) of the low-end high-pass: the closed-box law, or the free-air driver for an open back.
    pub fn low_end(&self) -> (f64, f64) {
        if self.vb > 0.0 {
            let k = (1.0 + self.drivers * self.vas / self.vb).sqrt();
            (self.fs * k, self.qts * k)
        } else {
            (self.fs, self.qts)
        }
    }
}

/// The first three cabinets model 12-inch speakers in open and closed boxes.
/// The other three use measured close-microphone responses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cabinet {
    OpenSingle,
    ClosedPair,
    #[default]
    ClosedFour,
    ConeOpen,
    ConePair,
    ConeFour,
}

/// One measured cabinet at one microphone place: the low shelf (Hz, Q, dB: the box's low end down to its floor at
/// DC), the peaks (Hz, Q, dB), the two low-passes.
#[derive(Clone, Copy, Debug)]
pub struct ConeFit {
    pub low_shelf: [f32; 3],
    pub peaks: &'static [[f32; 3]],
    pub low_pass: [[f32; 2]; 2],
}

impl Cabinet {
    pub const ALL: [Cabinet; 6] = [
        Cabinet::OpenSingle,
        Cabinet::ClosedPair,
        Cabinet::ClosedFour,
        Cabinet::ConeOpen,
        Cabinet::ConePair,
        Cabinet::ConeFour,
    ];

    /// The measured cabinets have filters fitted to a close microphone.
    pub(super) fn cone(self) -> Option<&'static ConeFit> {
        match self {
            Cabinet::ConeOpen => Some(&super::cone_fits::OPEN),
            Cabinet::ConePair => Some(&super::cone_fits::PAIR),
            Cabinet::ConeFour => Some(&super::cone_fits::FOUR),
            _ => None,
        }
    }

    /// The speaker the power stage pushes into: the measured cabinets' (their impedance identified with our law;
    /// the coil's resistance, inductance and eddy-current loss and the tubes' source resistance came out as the
    /// figures Zollner publishes for 12-inch guitar speakers, "Physics of the Electric Guitar" 11.3 and 11.6);
    /// the first family drives a resistor.
    pub(super) fn speaker(self) -> Option<Speaker> {
        let (rm, fm, qm) = match self {
            Cabinet::ConeOpen => (47.667, 75.0, 5.0),
            Cabinet::ConePair => (58.495, 116.879, 7.791),
            Cabinet::ConeFour => (65.716, 116.879, 7.791),
            _ => return None,
        };
        Some(Speaker { re: 6.5, l: 0.9e-3, rx: 40.0, rm, fm, qm, rp: 200.0, rn: 8.0 })
    }

    pub(super) fn parts(self) -> CabinetParts {
        match self {
            Cabinet::ConeOpen | Cabinet::ConePair | Cabinet::ConeFour => {
                unreachable!("measured cabinets use their cone fits")
            }
            Cabinet::OpenSingle => CabinetParts {
                fs: 90.0,
                qts: 0.75,
                vas: 0.085,
                drivers: 1.0,
                vb: 0.0,
                path: 0.55,
                dip_hz: 1150.0,
                dip_db: -3.0,
                breakup_hz: 3200.0,
                breakup_db: 4.5,
                top_hz: 6200.0,
            },
            Cabinet::ClosedPair => CabinetParts {
                fs: 75.0,
                qts: 0.6,
                vas: 0.105,
                drivers: 2.0,
                vb: 0.075,
                path: 0.0,
                dip_hz: 1500.0,
                dip_db: -4.0,
                breakup_hz: 2500.0,
                breakup_db: 4.0,
                top_hz: 5000.0,
            },
            Cabinet::ClosedFour => CabinetParts {
                fs: 75.0,
                qts: 0.55,
                vas: 0.060,
                drivers: 4.0,
                vb: 0.125,
                path: 0.0,
                dip_hz: 1250.0,
                dip_db: -5.0,
                breakup_hz: 2800.0,
                breakup_db: 6.0,
                top_hz: 4300.0,
            },
        }
    }
}

const SPEED_OF_SOUND: f64 = 343.0;

/// The most biquads a cabinet runs.
const MAX_STAGES: usize = 20;

#[derive(Clone, Copy, Debug, Default)]
pub struct CabinetFilter {
    stages: [Biquad; MAX_STAGES],
    count: usize,
}

impl CabinetFilter {
    fn set_cone(&mut self, fit: &ConeFit, rate: f32) {
        let cap = |hz: f32| hz.min(0.45 * rate);
        let [hz, q, db] = fit.low_shelf;
        self.stages[0].set(BiquadKind::LowShelf, cap(hz), q, db, rate);
        let mut n = 1;
        for &[hz, q, db] in fit.peaks {
            self.stages[n].set(BiquadKind::Peak, cap(hz), q, db, rate);
            n += 1;
        }
        for [hz, q] in fit.low_pass {
            self.stages[n].set(BiquadKind::LowPass, cap(hz), q, 0.0, rate);
            n += 1;
        }
        self.count = n;
    }

    pub fn new(cabinet: Cabinet, rate: f64) -> Self {
        let mut filter = Self::default();
        match cabinet.cone() {
            Some(fit) => filter.set_cone(fit, rate as f32),
            None => filter.set(&cabinet.parts(), 0.25, rate),
        }
        filter
    }

    pub fn set(&mut self, parts: &CabinetParts, mic: f64, sr: f64) {
        self.count = 7;
        let sr32 = sr as f32;
        let cap = |hz: f64| (hz.min(0.45 * sr)) as f32;
        let (fc, q) = parts.low_end();
        self.stages[0].set(BiquadKind::HighPass, cap(fc), q as f32, 0.0, sr32);
        if parts.vb > 0.0 {
            self.stages[1].set(BiquadKind::Peak, 1000.0, 0.7, 0.0, sr32);
        } else {
            self.stages[1].set(
                BiquadKind::HighPass1,
                cap(SPEED_OF_SOUND / (std::f64::consts::TAU * parts.path)),
                0.7,
                0.0,
                sr32,
            );
        }
        let mic = mic.clamp(0.0, 1.0);
        self.stages[2].set(BiquadKind::Peak, cap(parts.dip_hz), 1.3, parts.dip_db as f32, sr32);
        self.stages[3].set(
            BiquadKind::Peak,
            cap(parts.breakup_hz * (1.0 - 0.12 * mic)),
            2.0,
            (parts.breakup_db * (1.0 - 0.5 * mic)) as f32,
            sr32,
        );
        let top = parts.top_hz * 2f64.powf(-1.6 * mic);
        self.stages[4].set(BiquadKind::LowPass, cap(top), 0.71, 0.0, sr32);
        self.stages[5].set(BiquadKind::LowPass, cap(1.5 * top), 0.9, 0.0, sr32);
        self.stages[6].set(BiquadKind::LowPass, cap(2.6 * top), 0.6, 0.0, sr32);
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        self.stages[..self.count].iter_mut().fold(x, |v, b| b.process(v))
    }
}
