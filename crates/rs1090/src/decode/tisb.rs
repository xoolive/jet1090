//! TIS-B specific formats (DO-260B §2.2.17.3)
//!
//! Fine TIS-B messages (DF=18, CF=2 or CF=5) mostly follow the DF=17 layouts
//! and are decoded with the [`ME`] decoders; this module covers where they
//! differ: the coarse airborne position message (CF=3) and the velocity
//! message, which carries NACp, NACv and SIL in other bits than DF=17.

use super::adsb::ME;
use super::bds::bds05::{
    decode_ac12, AirbornePosition, Source, SurveillanceStatus,
};
use super::cpr::CPRFormat;
use deku::no_std_io::Cursor;
use deku::reader::Reader;
use serde::{Deserialize, Serialize};

/// Reads `len` bits of a 56-bit ME field, from ME bit `first` (1-indexed,
/// MSB first, as in DO-260B).
pub(crate) fn me_bits(me: u64, first: u32, len: u32) -> u64 {
    (me >> (57 - first - len)) & ((1 << len) - 1)
}

/// TIS-B Coarse Airborne Position Message (DF=18, CF=3)
///
/// Per DO-260B §2.2.17.3.5, the ME field is laid out as follows:
///
/// | IMF | SS | SVID | ALT | GTS | TRK | GS | F | LAT-CPR | LON-CPR |
/// | --- | -- | ---- | --- | --- | --- | -- | - | ------- | ------- |
/// | 1   | 2  | 4    | 12  | 1   | 5   | 6  | 1 | 12      | 12      |
///
/// Positions are encoded with a 12-bit CPR (DO-260B §A.1.7).
#[derive(Debug, PartialEq, Serialize, Deserialize, Copy, Clone)]
pub struct CoarsePosition {
    /// Surveillance Status (bits 2-3)
    #[serde(skip)]
    pub ss: SurveillanceStatus,

    /// Service Volume ID (bits 4-7): identifies the TIS-B site that
    /// delivered the surveillance data
    pub svid: u8,

    /// Pressure altitude (bits 8-19), in ft
    #[serde(rename = "altitude")]
    pub alt: Option<i32>,

    /// Ground track angle (bits 21-25), in degrees, LSB = 360/32 degrees;
    /// None when the ground track status (bit 20) is not valid
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<f64>,

    /// Ground speed (bits 26-31), in kts, as the center of the 32 kt band
    /// it is encoded in (DO-260B Table 2-111); None if not available
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groundspeed: Option<f64>,

    /// CPR format (bit 32)
    pub parity: CPRFormat,

    /// 12-bit CPR encoded latitude (bits 33-44)
    pub lat_cpr: u16,

    /// 12-bit CPR encoded longitude (bits 45-56)
    pub lon_cpr: u16,

    /// Decoded latitude, in degrees
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,

    /// Decoded longitude, in degrees
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
}

impl CoarsePosition {
    /// Decodes the 56 bits of the ME field
    pub fn from_me(me: u64) -> Self {
        let ss = match me_bits(me, 2, 2) {
            1 => SurveillanceStatus::PermanentAlert,
            2 => SurveillanceStatus::TemporaryAlert,
            3 => SurveillanceStatus::SPICondition,
            _ => SurveillanceStatus::NoCondition,
        };
        let ac12 = me_bits(me, 8, 12) as u16;
        let bytes = [(ac12 >> 4) as u8, ((ac12 & 0xf) << 4) as u8];
        let mut cursor = Cursor::new(&bytes);
        let alt = decode_ac12(&mut Reader::new(&mut cursor)).ok().flatten();
        let track = (me_bits(me, 20, 1) == 1)
            .then(|| me_bits(me, 21, 5) as f64 * 360. / 32.);
        let groundspeed = match me_bits(me, 26, 6) {
            0 => None,
            1 => Some(8.),
            63 => Some(1968.),
            n => Some(32. * (n as f64 - 1.)),
        };
        let parity = if me_bits(me, 32, 1) == 1 {
            CPRFormat::Odd
        } else {
            CPRFormat::Even
        };
        Self {
            ss,
            svid: me_bits(me, 4, 4) as u8,
            alt,
            track,
            groundspeed,
            parity,
            lat_cpr: me_bits(me, 33, 12) as u16,
            lon_cpr: me_bits(me, 45, 12) as u16,
            latitude: None,
            longitude: None,
        }
    }

    /// The equivalent airborne position, for CPR decoding.
    ///
    /// CPR decoding only depends on the encoded values as a fraction of the
    /// 2^Nb range: a 12-bit value shifted by 5 bits is the 17-bit value of
    /// the same fraction (DO-260B §A.1.7).
    pub(crate) fn airborne(&self) -> AirbornePosition {
        AirbornePosition {
            nuc_p: 0,
            ss: self.ss,
            saf_or_nicb: None,
            alt: self.alt,
            source: Source::Barometric,
            time_sync: false,
            parity: self.parity,
            lat_cpr: u32::from(self.lat_cpr) << 5,
            lon_cpr: u32::from(self.lon_cpr) << 5,
            latitude: None,
            longitude: None,
        }
    }
}

/// Fixes the fields of a TIS-B velocity message (DO-260B §2.2.17.3.4) that
/// the DF=17 decoder reads in other bits. Its NACp (bits 10-13) is decoded
/// into [`super::ControlField::nac_p`].
///
/// When the GEO flag (bit 36) is 0, bits 47-56 carry NIC supplement-A, NACv
/// and SIL, instead of the geometric height difference from barometric
/// altitude; when it is 1, the message has no NACv.
pub(crate) fn fix_velocity(me: &mut ME, me_bits_: u64) {
    let ME::BDS09(velocity) = me else {
        return;
    };
    if me_bits(me_bits_, 36, 1) == 0 {
        velocity.nac_v = me_bits(me_bits_, 48, 3) as u8;
        velocity.geo_minus_baro = None;
    } else {
        velocity.nac_v = 0;
    }
}
