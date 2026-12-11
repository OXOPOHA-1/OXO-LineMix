//! Each preamp has its own plate loads, cathode bias, coupling capacitors and tone
//! stack. The first four circuits follow classic amplifier schematics. The other
//! four use Rebeat's component fits to measured amplifiers and their speaker loads.

use super::power::{PowerLaw, PowerParts};
use super::tone_stack::StackParts;
use super::triode::StageParts;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Circuit {
    #[default]
    CleanScooped,
    CrunchWarm,
    CrunchHot,
    HighGainFive,
    OpenClean,
    PlateCrunch,
    PlateLead,
    TightHigh,
}

#[derive(Clone, Copy, Debug)]
pub struct CircuitParts {
    /// the voltage feeding the preamp's decoupling chain
    pub supply: f64,
    pub stages: &'static [StageParts],
    /// the stage whose grid is fed through the gain pot
    pub gain_before: usize,
    pub r_pot: f64,
    /// a capacitor across the gain pot's upper part (F), 0 = none
    pub bright: f64,
    /// the measured circuits' bright law (0 = none): a shelf at this corner lifting the highs by 1 / pot (the pot's
    /// own loss given back), at most `BRIGHT_SHELF_MAX` - identified from the measured pot-and-bright response
    pub bright_shelf_hz: f64,
    /// the measured circuits' grid law per stage: [share kept by the grid, charge time (s), leak time (s)]
    /// (measured on the bench; empty: the diode law)
    pub knees: &'static [[f64; 3]],
    /// the stage whose plate feeds the tone stack
    pub stack_after: usize,
    pub stack: StackParts,
    pub power: PowerParts,
}

const fn stage(
    [r_plate, r_cathode, c_cathode, c_couple, r_leak, r_stop, r_decouple, r_load, divider]: [f64; 9],
) -> StageParts {
    StageParts { r_plate, r_cathode, c_cathode, c_couple, r_leak, r_stop, r_decouple, r_load, divider }
}

const CLEAN: [StageParts; 2] = [
    stage([100e3, 1.5e3, 25e-6, 0.0, 1e6, 68e3, 22e3, 220e3, 1.0]),
    stage([100e3, 1.5e3, 25e-6, 22e-9, 1e6, 33e3, 10e3, 1e6, 1.0]),
];
const CRUNCH: [StageParts; 2] = [
    stage([100e3, 2.7e3, 0.68e-6, 0.0, 1e6, 68e3, 22e3, 1e6, 1.0]),
    stage([100e3, 1.5e3, 0.0, 22e-9, 1e6, 47e3, 10e3, 1e6, 0.5]),
];
const HOT: [StageParts; 3] = [
    stage([100e3, 2.7e3, 0.68e-6, 0.0, 1e6, 68e3, 22e3, 1e6, 1.0]),
    stage([100e3, 1.5e3, 0.0, 22e-9, 1e6, 47e3, 15e3, 470e3, 0.5]),
    stage([100e3, 10e3, 0.0, 22e-9, 470e3, 47e3, 10e3, 1e6, 1.0]),
];
const HIGH: [StageParts; 5] = [
    stage([220e3, 1.5e3, 1e-6, 0.0, 1e6, 68e3, 47e3, 1e6, 1.0]),
    stage([100e3, 10e3, 0.0, 10e-9, 1e6, 100e3, 22e3, 470e3, 1.0]),
    stage([100e3, 1.5e3, 1e-6, 3.3e-9, 470e3, 47e3, 22e3, 470e3, 0.6]),
    stage([100e3, 15e3, 0.0, 22e-9, 470e3, 47e3, 10e3, 1e6, 1.0]),
    stage([100e3, 1.5e3, 1e-6, 22e-9, 1e6, 47e3, 10e3, 100e3, 1.0]),
];

/// The measured circuits' bright shelf lifts the highs at most this much (the lift measured at low gain settings).
pub const BRIGHT_SHELF_MAX: f64 = 4.0;

const OPEN_CLEAN: [StageParts; 2] = [
    stage([1.2926e5, 1.4835e3, 2.5772e-5, 0.0, 1.0071e6, 3.4548e4, 1.4555e4, 3.6224e5, 1.03430]),
    stage([1.5526e5, 1.4835e3, 2.2677e-5, 1.9029e-8, 1.0477e6, 7.1901e4, 1.2856e4, 2.4592e5, 1.10349]),
];
const PLATE_CRUNCH: [StageParts; 2] = [
    stage([9.9583e4, 2.6474e3, 7.1831e-7, 0.0, 1.4149e6, 6.8907e4, 2.1317e3, 8.3377e6, 1.04870]),
    stage([1.1284e5, 1.0000e4, 0.0, 5.4669e-9, 5.4011e6, 4.7699e5, 1.8142e4, 4.6774e5, 1.09531]),
];
const PLATE_LEAD: [StageParts; 3] = [
    stage([1.1515e5, 2.6472e3, 7.1835e-7, 0.0, 1.0494e6, 7.0123e4, 3.0909e3, 6.7059e5, 1.06682]),
    stage([1.8989e5, 1.0000e4, 0.0, 9.2874e-9, 2.9223e6, 5.2006e5, 3.1775e3, 1.7440e5, 1.19166]),
    stage([1.4018e5, 1.4835e3, 7.0089e-7, 1.0607e-8, 2.4814e6, 4.9385e5, 1.2911e4, 2.9531e5, 0.49151]),
];
const TIGHT_HIGH: [StageParts; 5] = [
    stage([9.7187e4, 1.7755e3, 1.0383e-6, 0.0, 9.5182e5, 3.4455e4, 1.0107e3, 9.9661e6, 1.03620]),
    stage([1.2514e5, 2.6474e3, 1.0563e-6, 7.8294e-10, 3.6110e6, 4.8548e5, 1.0012e3, 4.5895e5, 1.14390]),
    stage([4.6317e5, 3.9011e4, 0.0, 1.4080e-8, 1.6121e6, 6.5499e4, 1.0088e3, 1.1315e5, 0.53307]),
    stage([1.4990e5, 1.4813e3, 1.0338e-6, 5.1141e-10, 2.2961e6, 3.9350e5, 1.1042e3, 2.0135e5, 0.75113]),
    stage([2.9612e5, 1.0000e4, 0.0, 3.3264e-9, 5.7048e6, 4.7363e5, 1.4925e4, 1.3118e5, 0.54489]),
];

impl Circuit {
    pub const ALL: [Circuit; 8] = [
        Circuit::CleanScooped,
        Circuit::CrunchWarm,
        Circuit::CrunchHot,
        Circuit::HighGainFive,
        Circuit::OpenClean,
        Circuit::PlateCrunch,
        Circuit::PlateLead,
        Circuit::TightHigh,
    ];

    /// The fitted circuits use higher precision for their high-impedance grid networks.
    pub(super) fn measured(self) -> bool {
        matches!(self, Circuit::OpenClean | Circuit::PlateCrunch | Circuit::PlateLead | Circuit::TightHigh)
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub(super) fn parts(self) -> CircuitParts {
        match self {
            Circuit::CleanScooped => CircuitParts {
                supply: 330.0,
                stages: &CLEAN,
                gain_before: 1,
                r_pot: 1e6,
                bright: 47e-12,
                bright_shelf_hz: 0.0,
                knees: &[],
                stack_after: 0,
                stack: StackParts { r1: 250e3, r2: 250e3, r3: 10e3, r4: 100e3, c1: 250e-12, c2: 100e-9, c3: 47e-9 },
                power: PowerParts {
                    law: PowerLaw::Classic,
                    inverter_gain: 22.0,
                    bias_volts: 45.0,
                    idle: 0.35,
                    feedback: 4.0,
                    presence_hz: 3500.0,
                    resonance_hz: 100.0,
                    r_supply: 110.0,
                    c_supply: 70e-6,
                    b_plus: 440.0,
                    i_full: 0.25,
                    ot_low_hz: 45.0,
                    ot_high_hz: 14000.0,
                },
            },
            Circuit::CrunchWarm => CircuitParts {
                supply: 320.0,
                stages: &CRUNCH,
                gain_before: 1,
                r_pot: 1e6,
                bright: 470e-12,
                bright_shelf_hz: 0.0,
                knees: &[],
                stack_after: 1,
                stack: StackParts { r1: 220e3, r2: 1e6, r3: 25e3, r4: 33e3, c1: 470e-12, c2: 22e-9, c3: 22e-9 },
                power: PowerParts {
                    law: PowerLaw::Classic,
                    inverter_gain: 28.0,
                    bias_volts: 38.0,
                    idle: 0.25,
                    feedback: 1.5,
                    presence_hz: 3200.0,
                    resonance_hz: 90.0,
                    r_supply: 450.0,
                    c_supply: 50e-6,
                    b_plus: 460.0,
                    i_full: 0.27,
                    ot_low_hz: 55.0,
                    ot_high_hz: 11000.0,
                },
            },
            Circuit::CrunchHot => CircuitParts {
                supply: 320.0,
                stages: &HOT,
                gain_before: 1,
                r_pot: 1e6,
                bright: 470e-12,
                bright_shelf_hz: 0.0,
                knees: &[],
                stack_after: 2,
                stack: StackParts { r1: 220e3, r2: 1e6, r3: 25e3, r4: 33e3, c1: 470e-12, c2: 22e-9, c3: 22e-9 },
                power: PowerParts {
                    law: PowerLaw::Classic,
                    inverter_gain: 28.0,
                    bias_volts: 38.0,
                    idle: 0.22,
                    feedback: 1.5,
                    presence_hz: 3200.0,
                    resonance_hz: 90.0,
                    r_supply: 300.0,
                    c_supply: 50e-6,
                    b_plus: 460.0,
                    i_full: 0.2,
                    ot_low_hz: 55.0,
                    ot_high_hz: 11000.0,
                },
            },
            Circuit::HighGainFive => CircuitParts {
                supply: 300.0,
                stages: &HIGH,
                gain_before: 1,
                r_pot: 1e6,
                bright: 0.0,
                bright_shelf_hz: 0.0,
                knees: &[],
                stack_after: 4,
                stack: StackParts { r1: 250e3, r2: 1e6, r3: 25e3, r4: 47e3, c1: 500e-12, c2: 22e-9, c3: 22e-9 },
                power: PowerParts {
                    law: PowerLaw::Classic,
                    inverter_gain: 20.0,
                    bias_volts: 45.0,
                    idle: 0.3,
                    feedback: 2.5,
                    presence_hz: 3000.0,
                    resonance_hz: 110.0,
                    r_supply: 150.0,
                    c_supply: 100e-6,
                    b_plus: 460.0,
                    i_full: 0.25,
                    ot_low_hz: 45.0,
                    ot_high_hz: 10000.0,
                },
            },
            Circuit::OpenClean => CircuitParts {
                supply: 345.34,
                stages: &OPEN_CLEAN,
                gain_before: 1,
                r_pot: 1e6,
                bright: 0.0,
                bright_shelf_hz: 0.0,
                knees: &[[0.03409, 0.0352, 1.034], [0.01186, 0.002024, 0.022]],
                stack_after: 0,
                stack: StackParts { r1: 2.5e5, r2: 2.5e5, r3: 1.0e4, r4: 1.0e5, c1: 2.5e-10, c2: 1.0e-7, c3: 4.7e-8 },
                power: PowerParts {
                    law: PowerLaw::Loaded { order: 4.0, attack_s: 0.01 },
                    inverter_gain: 19.2308,
                    bias_volts: 40.0,
                    idle: 0.15,
                    feedback: 1.1538,
                    presence_hz: 4000.0,
                    resonance_hz: 120.0,
                    r_supply: 82.1736,
                    c_supply: 5.1111e-5,
                    b_plus: 450.0,
                    i_full: 0.25,
                    ot_low_hz: 35.0,
                    ot_high_hz: 12000.0,
                },
            },
            Circuit::PlateCrunch => CircuitParts {
                supply: 308.64,
                stages: &PLATE_CRUNCH,
                gain_before: 1,
                r_pot: 1e6,
                bright: 0.0,
                bright_shelf_hz: 400.0,
                knees: &[[0.01734, 0.0692, 1.068], [0.002547, 0.010366, 0.03234]],
                stack_after: 1,
                stack: StackParts {
                    r1: 2.5e5,
                    r2: 1.1364e6,
                    r3: 2.8410e4,
                    r4: 3.7501e4,
                    c1: 4.1360e-10,
                    c2: 1.9360e-8,
                    c3: 1.9360e-8,
                },
                power: PowerParts {
                    law: PowerLaw::Loaded { order: 2.0, attack_s: 0.01 },
                    inverter_gain: 26.3158,
                    bias_volts: 40.0,
                    idle: 0.1,
                    feedback: 1.3158,
                    presence_hz: 5000.0,
                    resonance_hz: 100.0,
                    r_supply: 234.774,
                    c_supply: 3.1946e-5,
                    b_plus: 450.0,
                    i_full: 0.25,
                    ot_low_hz: 40.0,
                    ot_high_hz: 11000.0,
                },
            },
            Circuit::PlateLead => CircuitParts {
                supply: 320.0,
                stages: &PLATE_LEAD,
                gain_before: 1,
                r_pot: 1e6,
                bright: 0.0,
                bright_shelf_hz: 400.0,
                knees: &[[0.01734, 0.0692, 1.068], [0.002547, 0.010366, 0.03234], [0.002547, 0.010366, 0.03234]],
                stack_after: 2,
                stack: StackParts {
                    r1: 2.5e5,
                    r2: 1.1364e6,
                    r3: 2.8410e4,
                    r4: 3.7501e4,
                    c1: 4.1360e-10,
                    c2: 1.9360e-8,
                    c3: 1.9360e-8,
                },
                power: PowerParts {
                    law: PowerLaw::Loaded { order: 2.0, attack_s: 0.01 },
                    inverter_gain: 26.3158,
                    bias_volts: 40.0,
                    idle: 0.1,
                    feedback: 1.3158,
                    presence_hz: 5000.0,
                    resonance_hz: 100.0,
                    r_supply: 234.774,
                    c_supply: 3.1946e-5,
                    b_plus: 450.0,
                    i_full: 0.25,
                    ot_low_hz: 40.0,
                    ot_high_hz: 11000.0,
                },
            },
            Circuit::TightHigh => CircuitParts {
                supply: 347.94,
                stages: &TIGHT_HIGH,
                gain_before: 1,
                r_pot: 1e6,
                bright: 0.0,
                bright_shelf_hz: 0.0,
                knees: &[
                    [0.03409, 0.0352, 1.034],
                    [0.002547, 0.0010366, 0.003234],
                    [0.01186, 0.0022264, 0.0242],
                    [0.002547, 0.0004712, 0.00147],
                    [0.002547, 0.010366, 0.02068],
                ],
                stack_after: 4,
                stack: StackParts { r1: 2.5e5, r2: 1.0e6, r3: 2.5e4, r4: 4.7e4, c1: 4.7e-10, c2: 2.2e-8, c3: 2.2e-8 },
                power: PowerParts {
                    law: PowerLaw::Loaded { order: 4.0, attack_s: 0.01 },
                    inverter_gain: 20.0,
                    bias_volts: 40.0,
                    idle: 0.15,
                    feedback: 1.5,
                    presence_hz: 3500.0,
                    resonance_hz: 90.0,
                    r_supply: 153.1908,
                    c_supply: 6.5278e-5,
                    b_plus: 450.0,
                    i_full: 0.25,
                    ot_low_hz: 30.0,
                    ot_high_hz: 10000.0,
                },
            },
        }
    }
}
