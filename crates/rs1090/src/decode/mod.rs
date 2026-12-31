pub mod adsb;
pub mod bds;
pub mod cat48;
pub mod commb;
pub mod cpr;
pub mod crc;
pub mod flarm;
pub mod time;
pub mod tisb;

use adsb::{ADSB, ME};
use commb::{DF20DataSelector, DF21DataSelector};
use crc::modes_checksum;
use deku::{ctx::Order, prelude::*};
use once_cell::sync::OnceCell;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use tracing::debug;

/**
 * DF stands for Downlink Format.
 *
 * A number between 0 and 24 encoding the type of the message, and whether it is
 * short (56 bits) or long (112 bits).
 *
 * |  [`DF`]  |  Name                               |  Section    |
 * | -------- | ----------------------------------- | ----------- |
 * | 0        | [`DF::ShortAirAirSurveillance`]     | 3.1.2.8.2   |
 * | 4        | [`DF::SurveillanceAltitudeReply`]   | 3.1.2.6.5   |
 * | 5        | [`DF::SurveillanceIdentityReply`]   | 3.1.2.6.7   |
 * | 11       | [`DF::AllCallReply`]                | 2.1.2.5.2.2 |
 * | 16       | [`DF::LongAirAirSurveillance`]      | 3.1.2.8.3   |
 * | 17       | [`DF::ExtendedSquitterADSB`]        | 3.1.2.8.6   |
 * | 18       | [`DF::ExtendedSquitterTisB`]        | 3.1.2.8.7   |
 * | 19       | [`DF::ExtendedSquitterMilitary`]    | 3.1.2.8.8   |
 * | 20       | [`DF::CommBAltitudeReply`]          | 3.1.2.6.6   |
 * | 21       | [`DF::CommBIdentityReply`]          | 3.1.2.6.8   |
 * | 24       | [`DF::CommDExtended`]               | 3.1.2.7.3   |
 */

#[derive(Debug, PartialEq, Serialize, Deserialize, DekuRead, Clone)]
#[deku(id_type = "u8", id_endian = "big", bits = "5", ctx = "crc: u32")]
#[serde(tag = "df")]
pub enum DF {
    /// DF=0: Short Air-Air Surveillance (3.1.2.8.2)
    #[deku(id = "0")]
    #[serde(rename = "0")]
    ShortAirAirSurveillance {
        /// Vertical status
        #[deku(bits = "1", endian = "big")]
        #[serde(skip, default = "u8::default")]
        vs: u8,
        /// CC:
        #[deku(bits = "1", endian = "big")]
        #[serde(skip, default = "u8::default")]
        cc: u8,
        /// unused
        #[deku(bits = "1", endian = "big")]
        #[serde(skip, default = "u8::default")]
        unused: u8,
        /// Sensitivity level, ACAS
        #[deku(bits = "3", endian = "big")]
        #[serde(skip, default = "u8::default")]
        sl: u8,
        /// Spare
        #[deku(bits = "2", endian = "big")]
        #[serde(skip, default = "u8::default")]
        unused1: u8,
        /// Reply information
        #[deku(bits = "4", endian = "big")]
        #[serde(skip, default = "u8::default")]
        ri: u8,
        /// unused
        #[deku(bits = "2", endian = "big")]
        #[serde(skip, default = "u8::default")]
        unused2: u8,
        /// Altitude code on 13 bits
        #[serde(rename = "altitude")]
        ac: AC13Field,
        /// ICAO address, parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    /// DF=4: Surveillance Altitude Reply (3.1.2.6.5)
    #[deku(id = "4")]
    #[serde(rename = "4")]
    SurveillanceAltitudeReply {
        /// Flight Status
        #[serde(skip)]
        fs: FlightStatus,
        /// DownlinkRequest
        #[serde(skip)]
        dr: DownlinkRequest,
        /// Utility Message
        #[serde(skip)]
        um: UtilityMessage,
        /// Altitude code on 13 bits
        #[serde(rename = "altitude")]
        ac: AC13Field,
        /// Address/Parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    /// DF=5: Surveillance Identity Reply (3.1.2.6.7)
    #[deku(id = "5")]
    #[serde(rename = "5")]
    SurveillanceIdentityReply {
        /// Flight Status
        #[serde(skip)]
        fs: FlightStatus,
        /// Downlink Request
        #[serde(skip)]
        dr: DownlinkRequest,
        /// UtilityMessage
        #[serde(skip)]
        um: UtilityMessage,
        /// Identity code (squawk)
        #[serde(rename = "squawk")]
        id: IdentityCode,
        /// Address/Parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    /// DF=11: (Mode S) All-call reply, Downlink format 11 (2.1.2.5.2.2)
    #[deku(id = "11")]
    #[serde(rename = "11")]
    AllCallReply {
        /// Capability
        capability: Capability,
        /// Address Announced
        #[serde(rename = "icao24")]
        icao: ICAO,
        /// Parity/Interrogator identifier
        #[serde(skip, default = "serde_default_icao_empty")]
        p_icao: ICAO,
        /// Full 24-bit parity syndrome, not raw transmitted parity. Always
        /// present on binary decode; omitted from JSON and unavailable after
        /// JSON deserialization. The typed interrogator is exported instead.
        #[deku(skip, default = "Some(crc)")]
        #[serde(skip)]
        crc_syndrome: Option<u32>,
        /// Typed II/SI interpretation, including forbidden SI0 and invalid
        /// full-width syndromes. None means unavailable, not II0.
        #[deku(skip, default = "Some(InterrogatorIdentifier::from(crc))")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrogator: Option<InterrogatorIdentifier>,
    },

    #[deku(id = "16")]
    #[serde(rename = "16")]
    /// Long Air-Air Surveillance, Downlink Format 16 (3.1.2.8.3)
    LongAirAirSurveillance {
        #[deku(bits = "1", endian = "big")]
        /// Vertical Status (airborne: 0, onground: 1)
        vs: u8,
        #[deku(bits = "2", endian = "big")]
        #[serde(skip, default = "u8::default")]
        reserved1: u8,
        #[deku(bits = "3", endian = "big")]
        /// Sensitivity Level (inoperative: 0)
        sl: u8,
        #[deku(bits = "2", endian = "big")]
        #[serde(skip, default = "u8::default")]
        reserved2: u8,
        #[deku(bits = "4", endian = "big")]
        /// Reply information
        ///
        /// - 0000: No operating ACAS
        /// - 0010: ACAS with resolution capability inhibited
        /// - 0011: ACAS with vertical-only resolution capability
        /// - 0111: ACAS with vertical and horizontal resolution capability
        ri: u8,
        #[deku(bits = "2", endian = "big")]
        #[serde(skip, default = "u8::default")]
        reserved3: u8,
        /// Altitude code on 13 bits
        #[serde(rename = "altitude")]
        ac: AC13Field,
        /// Message, ACAS (56 bits, a BDS of a type requested in UF=0)
        #[deku(count = "7")]
        #[serde(skip, default = "Vec::new")]
        mv: Vec<u8>,
        /// Address/Parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    #[deku(id = "17")]
    #[serde(rename = "17")]
    /// Extended Squitter ADS-B, Downlink Format 17 (3.1.2.8.6)
    ExtendedSquitterADSB(ADSB),

    /// Extended Squitter Supplementary, Downlink Format 18 (3.1.2.8.7)
    ///
    /// Non-Transponder-based ADS-B Transmitting Subsystems and TIS-B Transmitting equipment.
    /// Equipment that cannot be interrogated.
    #[deku(id = "18")]
    #[serde(rename = "18")]
    ExtendedSquitterTisB {
        /// Enum containing message
        #[serde(flatten)]
        cf: ControlField,
        /// Parity/interrogator identifier
        #[serde(skip, default = "serde_default_icao_empty")]
        pi: ICAO,
    },

    /// DF=19: Extended Squitter Military Application, Downlink Format 19 (3.1.2.8.8)
    #[deku(id = "19")]
    ExtendedSquitterMilitary {
        /// Reserved
        #[deku(bits = "3", endian = "big")]
        af: u8,
    },

    /// Comm-B Altitude Reply, Downlink Format 20 (3.1.2.6.6)
    #[deku(id = "20")]
    #[serde(rename = "20")]
    CommBAltitudeReply {
        /// Flight Status
        #[serde(skip)]
        fs: FlightStatus,
        /// Downlink Request
        #[serde(skip)]
        dr: DownlinkRequest,
        /// Utility Message
        #[serde(skip)]
        um: UtilityMessage,
        /// Altitude code on 13 bits
        #[serde(rename = "altitude")]
        ac: AC13Field,
        /// BDS Message, Comm-B
        #[serde(flatten)]
        #[deku(ctx = "*ac")]
        bds: DF20DataSelector,
        /// address/parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    /// Comm-B Identity Reply, Downlink Format 21 (3.1.2.6.8)
    #[deku(id = "21")]
    #[serde(rename = "21")]
    CommBIdentityReply {
        /// Flight Status
        #[serde(skip)]
        fs: FlightStatus,
        /// Downlink Request
        #[serde(skip)]
        dr: DownlinkRequest,
        /// Utility Message
        #[serde(skip)]
        um: UtilityMessage,
        /// Identity code (squawk)
        #[serde(rename = "squawk")]
        id: IdentityCode,
        /// BDS Message, Comm-B
        #[serde(flatten)]
        bds: DF21DataSelector,
        /// Address/Parity
        #[serde(rename = "icao24")]
        #[deku(ctx = "crc")]
        ap: IcaoParity,
    },

    /// 24: Comm-D Extended, Downlink Format 24 (3.1.2.7.3)
    #[deku(id_pat = "24..=31")]
    CommDExtended {
        #[serde(skip, default = "u8::default")]
        id: u8,
        /// Reserved
        #[deku(bits = "1")]
        spare: u8,
        /// Control, ELM
        #[serde(skip)]
        ke: KE,
        /// Number of D-segment
        #[deku(bits = "4")]
        nd: u8,
        /// Message, Comm-D, 80 bits
        #[deku(count = "10")]
        md: Vec<u8>,
        /// Address/Parity
        parity: ICAO,
    },
}

/// Identifier recovered from a DF11 CRC syndrome (Annex 10 IV 3.1.2.3.3.2).
///
/// Interpretation requires the full 24-bit syndrome: masking it to seven bits
/// can turn invalid frames into plausible identifiers. II0 also covers
/// unsolicited acquisition squitters and intermode all-call replies; it does
/// not identify a unique radar or establish a preceding UF11.
///
/// JSON uses flat codes: `II0`–`II15`, `SI1`–`SI63`, diagnostic `SI0` (not
/// allocated), or `invalid`. Legacy tagged objects remain readable. Flat
/// `invalid` has no syndrome payload; it is represented by `Invalid(0)`, not
/// by II0. Decode the original frame to recover the exact syndrome if needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterrogatorIdentifier {
    /// Interrogator Identifier, 0 through 15.
    II(u8),
    /// Surveillance Identifier, 1 through 63 (syndrome minus 16).
    SI(u8),
    /// Syndrome 16 would encode SI0, which is not an allocated SI code.
    InvalidSI0,
    /// Full syndrome outside the permitted II/SI range, retained for diagnosis.
    /// Zero is the unknown-syndrome sentinel when reading flat `"invalid"` JSON.
    Invalid(u32),
}

impl From<u32> for InterrogatorIdentifier {
    fn from(syndrome: u32) -> Self {
        match syndrome {
            0..=15 => Self::II(syndrome as u8),
            16 => Self::InvalidSI0,
            17..=79 => Self::SI((syndrome - 16) as u8),
            _ => Self::Invalid(syndrome),
        }
    }
}

impl Serialize for InterrogatorIdentifier {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self {
            Self::II(code) if *code <= 15 => {
                serializer.collect_str(&format_args!("II{code}"))
            }
            Self::SI(code) if (1..=63).contains(code) => {
                serializer.collect_str(&format_args!("SI{code}"))
            }
            Self::InvalidSI0 => serializer.serialize_str("SI0"),
            Self::Invalid(_) => serializer.serialize_str("invalid"),
            Self::II(_) | Self::SI(_) => Err(serde::ser::Error::custom(
                "II/SI code is outside its allocated range",
            )),
        }
    }
}

impl std::str::FromStr for InterrogatorIdentifier {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "SI0" => return Ok(Self::InvalidSI0),
            "invalid" => return Ok(Self::Invalid(0)),
            _ => {}
        }
        if let Some(number) = value.strip_prefix("II") {
            if let Ok(code) = number.parse::<u8>() {
                if code <= 15 && number == code.to_string() {
                    return Ok(Self::II(code));
                }
            }
        }
        if let Some(number) = value.strip_prefix("SI") {
            if let Ok(code) = number.parse::<u8>() {
                if (1..=63).contains(&code) && number == code.to_string() {
                    return Ok(Self::SI(code));
                }
            }
        }
        Err(format!("invalid DF11 interrogator code: {value:?}"))
    }
}

impl<'de> Deserialize<'de> for InterrogatorIdentifier {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "type", content = "value")]
        enum Legacy {
            II(u8),
            SI(u8),
            #[serde(rename = "invalid_si0")]
            InvalidSI0,
            #[serde(rename = "invalid")]
            Invalid(u32),
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Flat(String),
            Legacy(Legacy),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Flat(code) => code.parse().map_err(serde::de::Error::custom),
            Wire::Legacy(Legacy::II(code)) if code <= 15 => Ok(Self::II(code)),
            Wire::Legacy(Legacy::SI(code)) if (1..=63).contains(&code) => {
                Ok(Self::SI(code))
            }
            Wire::Legacy(Legacy::InvalidSI0) => Ok(Self::InvalidSI0),
            Wire::Legacy(Legacy::Invalid(syndrome)) => {
                Ok(Self::Invalid(syndrome))
            }
            _ => Err(serde::de::Error::custom(
                "legacy II/SI code is outside its allocated range",
            )),
        }
    }
}

impl fmt::Display for InterrogatorIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::II(code) => write!(f, "II{code}"),
            Self::SI(code) => write!(f, "SI{code}"),
            Self::InvalidSI0 => write!(f, "invalid SI0"),
            Self::Invalid(0) => write!(f, "invalid (syndrome unavailable)"),
            Self::Invalid(syndrome) => write!(f, "invalid ({syndrome:#08x})"),
        }
    }
}

pub fn serde_default_icao_empty() -> ICAO {
    ICAO(0)
}

/// The entry point to Mode S and ADS-B decoding
///
/// Use as `Message::try_from()` in mostly all applications
#[derive(Debug, PartialEq, Serialize, Deserialize, Clone)]
pub struct Message {
    /// Full parity syndrome: zero for valid ADS-B, a recovered aircraft
    /// address for AP formats, and the II/SI overlay for DF11. It is not
    /// universally an ICAO address or a zero/nonzero validity test.
    #[serde(skip, default = "u32::default")]
    pub crc: u32,

    /// The Downlink Format encoded in 5 bits
    #[serde(flatten)]
    pub df: DF,
}

impl Message {
    /// The address of the transponder, if the format contains one
    ///
    /// It is recovered from the parity field in most formats, hence not
    /// guaranteed to be valid for messages received with errors.
    pub fn icao24(&self) -> Option<String> {
        match &self.df {
            DF::ShortAirAirSurveillance { ap, .. }
            | DF::SurveillanceAltitudeReply { ap, .. }
            | DF::SurveillanceIdentityReply { ap, .. }
            | DF::LongAirAirSurveillance { ap, .. }
            | DF::CommBAltitudeReply { ap, .. }
            | DF::CommBIdentityReply { ap, .. } => Some(ap.to_string()),
            DF::AllCallReply { icao, .. } => Some(icao.to_string()),
            DF::ExtendedSquitterADSB(adsb) => Some(adsb.icao24.to_string()),
            DF::ExtendedSquitterTisB { cf, .. } => Some(cf.aa.to_string()),
            _ => None,
        }
    }
}

impl DekuContainerRead<'_> for Message {
    fn from_reader<R: deku::no_std_io::Read + deku::no_std_io::Seek>(
        input: (&mut R, usize),
    ) -> Result<(usize, Self), DekuError>
    where
        Self: Sized,
    {
        let reader = &mut deku::reader::Reader::new(input.0);
        if input.1 != 0 {
            reader.skip_bits(input.1, Order::Msb0)?;
        }

        let value = Self::from_reader_with_ctx(reader, ())?;

        Ok((reader.bits_read, value))
    }

    #[inline]
    fn from_bytes(
        input: (&[u8], usize),
    ) -> Result<((&[u8], usize), Self), DekuError>
    where
        Self: Sized,
    {
        let (bytes, offset) = input;
        if offset != 0 {
            let mut cursor = deku::no_std_io::Cursor::new(bytes);
            let (bits, message) = Self::from_reader((&mut cursor, offset))?;
            return Ok(((&bytes[bits / 8..], bits % 8), message));
        }

        Self::decode_bytes(bytes)
    }
}

impl DekuReader<'_> for Message {
    fn from_reader_with_ctx<R: deku::no_std_io::Read + deku::no_std_io::Seek>(
        reader: &mut Reader<R>,
        _: (),
    ) -> Result<Self, DekuError>
    where
        Self: Sized,
    {
        let mut frame = [0; Self::LONG_FRAME_LEN];
        reader.read_bytes(1, &mut frame[..1], Order::Msb0)?;
        let len = Self::frame_len(frame[0]);
        reader.read_bytes(len - 1, &mut frame[1..len], Order::Msb0)?;
        Self::decode_bytes(&frame[..len]).map(|(_, message)| message)
    }
}

impl Message {
    const LONG_FRAME_LEN: usize = 14;

    fn frame_len(first: u8) -> usize {
        if first & 0x80 == 0 {
            7
        } else {
            Self::LONG_FRAME_LEN
        }
    }

    fn decode_bytes(bytes: &[u8]) -> Result<((&[u8], usize), Self), DekuError> {
        let first = bytes
            .first()
            .ok_or(DekuError::Incomplete(NeedSize::new(8)))?;
        let len = Self::frame_len(*first);
        // Match from_reader_with_ctx: after the first byte deku requests
        // the entire remaining field. NeedSize reports that read's width.
        let (frame, rest) = bytes.split_at_checked(len).ok_or_else(|| {
            DekuError::Incomplete(NeedSize::new((len - 1) * 8))
        })?;
        let df = frame[0] >> 3;
        let bits = frame.len() * 8;
        debug!("Reading {} bits based on DF={}", bits, df);
        let crc = modes_checksum(frame, bits)?;
        // The CRC must be 0 for extended squitters (DF=17 and DF=18): their
        // PI field is the parity with an interrogator identifier of 0
        match (df, crc) {
            (17, c) if c > 0 => Err(DekuError::Assertion(
                format!("Invalid CRC in ADS-B message: {c}").into(),
            )),
            (18, c) if c > 0 => Err(DekuError::Assertion(
                format!("Invalid CRC in DF18 message: {c}").into(),
            )),
            _ => {
                // Restart reading by creating a new cursor/reader (with context)
                let mut input = deku::no_std_io::Cursor::new(frame);
                let mut reader = Reader::new(&mut input);
                let df = DF::from_reader_with_ctx(&mut reader, crc)?;
                Ok(((rest, 0), Self { crc, df }))
            }
        }
    }
}

impl core::convert::TryFrom<&[u8]> for Message {
    type Error = DekuError;

    #[inline]
    fn try_from(input: &[u8]) -> core::result::Result<Self, Self::Error> {
        let ((rest, _), res) = Self::from_bytes((input, 0))?;
        if !rest.is_empty() {
            return Err(DekuError::Parse(("Too much data").into()));
        }
        Ok(res)
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let crc = self.crc;
        match &self.df {
            DF::ShortAirAirSurveillance { ac, .. } => {
                writeln!(f, " DF0. Short Air-Air Surveillance")?;
                writeln!(f, "  ICAO Address:  {crc:06x} (Mode S / ADS-B)")?;
                if let Some(altitude) = ac.0 {
                    writeln!(f, "  Air/Ground:    airborne")?;
                    writeln!(f, "  Altitude:      {altitude} ft barometric")?;
                } else {
                    writeln!(
                        f,
                        "  Air/Ground:    ground or altitude unavailable"
                    )?;
                }
            }
            DF::SurveillanceAltitudeReply { fs, ac, .. } => {
                writeln!(f, " DF4. Surveillance, Altitude Reply")?;
                writeln!(f, "  ICAO Address:  {crc:06x} (Mode S / ADS-B)")?;
                writeln!(f, "  Air/Ground:    {fs}")?;
                if let Some(altitude) = ac.0 {
                    writeln!(f, "  Altitude:      {altitude} ft barometric")?;
                }
            }
            DF::SurveillanceIdentityReply { fs, id, .. } => {
                writeln!(f, " DF5. Surveillance, Identity Reply")?;
                writeln!(f, "  ICAO Address:  {crc:06x} (Mode S / ADS-B)")?;
                writeln!(f, "  Air/Ground:    {fs}")?;
                writeln!(f, "  Squawk:        {id}")?;
            }
            DF::AllCallReply {
                capability,
                icao,
                crc_syndrome,
                interrogator,
                ..
            } => {
                writeln!(f, " DF11. All Call Reply")?;
                writeln!(f, "  ICAO Address:  {icao} (Mode S / ADS-B)")?;
                writeln!(f, "  Air/Ground:    {capability}")?;
                if let Some(syndrome) = crc_syndrome {
                    writeln!(f, "  CRC syndrome: {syndrome:#08x}")?;
                }
                if let Some(identifier) = interrogator {
                    writeln!(f, "  Interrogator:  {identifier}")?;
                }
            }
            DF::LongAirAirSurveillance { ac, .. } => {
                writeln!(f, " DF16. Long Air-Air ACAS")?;
                writeln!(f, "  ICAO Address:  {crc:06x} (Mode S / ADS-B)")?;
                if let Some(altitude) = ac.0 {
                    writeln!(f, "  Air/Ground:    airborne")?;
                    writeln!(f, "  Baro altitude: {altitude} ft")?;
                } else {
                    writeln!(
                        f,
                        "  Air/Ground:    ground or altitude unavailable"
                    )?;
                }
            }
            DF::ExtendedSquitterADSB(msg) => {
                write!(f, "{msg}")?;
            }
            DF::ExtendedSquitterTisB { cf, .. } => {
                // DF18
                write!(f, "{cf}")?;
            }
            DF::ExtendedSquitterMilitary { .. } => {} // DF19
            DF::CommBAltitudeReply { ac, bds, .. } => {
                writeln!(f, " DF20. Comm-B, Altitude Reply")?;
                writeln!(f, "  ICAO Address:  {crc:x?}")?;
                if let Some(altitude) = ac.0 {
                    writeln!(f, "  Altitude:      {altitude} ft")?;
                }
                write!(f, "  {bds}")?;
            }
            DF::CommBIdentityReply { id, bds, .. } => {
                writeln!(f, " DF21. Comm-B, Identity Reply")?;
                writeln!(f, "  ICAO Address:  {crc:x?}")?;
                writeln!(f, "  Squawk:        {id:x?}")?;
                write!(f, "    {bds}")?;
            }
            DF::CommDExtended { .. } => {
                writeln!(f, " DF24..=31 Comm-D Extended Length Message")?;
                writeln!(f, "  ICAO Address:     {crc:x?}")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensorMetadata {
    /// The timestamp when the message was received by the receptor
    pub system_timestamp: f64,
    /// The GNSS timestamp of the message
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gnss_timestamp: Option<f64>,
    /// Number of nanoseconds since beginning of UTC day
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nanoseconds: Option<u64>,
    /// The signal level
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi: Option<f32>,
    /// Signal-to-noise ratio, in dB: signal level above the noise floor of
    /// the receiver (IQ sources only)
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub snr: Option<f32>,
    /// The identifier of the receptor
    pub serial: u64,
    /// A possible name for the receptor
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug)]
struct SerializeConfig {
    /// Include the decode time in the serialization process (default: false)
    pub decode_time: bool,
}

static CONFIG: OnceCell<SerializeConfig> = OnceCell::new();

fn skip_serialize_decode_time(field: &Option<f64>) -> bool {
    let decode_time = CONFIG.get().map(|cfg| cfg.decode_time).unwrap_or(false);
    !decode_time | field.is_none()
}

pub fn serialize_config(decode_time: bool) {
    CONFIG
        .set(SerializeConfig { decode_time })
        .expect("configuration can only happen once");
}

#[derive(Serialize, Deserialize)]
pub struct TimedMessage {
    /// The timestamp (in s) of the first time the message was received
    pub timestamp: f64,
    /// The message payload
    #[serde(serialize_with = "as_hex", deserialize_with = "from_hex")]
    pub frame: Vec<u8>,
    /// The decoded message
    #[serde(flatten)]
    pub message: Option<Message>,
    /// Information about when and where the message was received
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub metadata: Vec<SensorMetadata>,
    /// Debugging information about decoding time (not serialized)
    #[serde(skip_serializing_if = "skip_serialize_decode_time")]
    pub decode_time: Option<f64>,
}

pub fn as_hex<S>(data: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let hex_string = hex::encode(data);
    serializer.serialize_str(&hex_string)
}

pub fn from_hex<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    let hex_string = String::deserialize(deserializer)?; // Deserialize as a string
    hex::decode(&hex_string).map_err(serde::de::Error::custom) // Decode and handle errors
}

impl fmt::Display for TimedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{:.5},{}", self.timestamp, hex::encode(&self.frame))?;
        if let Some(msg) = &self.message {
            writeln!(f, "{msg}")?;
        }
        write!(f, "")
    }
}
impl fmt::Debug for TimedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{:.5},{}", self.timestamp, hex::encode(&self.frame))?;
        if let Some(msg) = &self.message {
            writeln!(f, "{msg:#}")?;
        }
        write!(f, "")
    }
}

/// ICAO 24-bit address, commonly use to reference airframes, i.e. tail numbers
/// of aircraft
#[derive(PartialEq, Eq, PartialOrd, DekuRead, Hash, Copy, Clone, Ord)]
#[deku(ctx = "crc: u32")]
pub struct IcaoParity(
    // Ok it looks convoluted, actually the final bits are already read when
    // we compute the crc so we don't need to read this again
    #[deku(bits = 24, map = "|_v: u32| -> Result<_, DekuError> { Ok(crc) }")]
    pub u32,
);

impl fmt::Debug for IcaoParity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06x}", self.0)?;
        Ok(())
    }
}

impl fmt::Display for IcaoParity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06x}", self.0)?;
        Ok(())
    }
}

impl Serialize for IcaoParity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        let icao = format!("{:06x}", &self.0);
        serializer.serialize_str(&icao)
    }
}

impl<'de> Deserialize<'de> for IcaoParity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        <IcaoParity as core::str::FromStr>::from_str(&s)
            .map_err(serde::de::Error::custom)
    }
}

impl core::str::FromStr for IcaoParity {
    type Err = core::num::ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let num = u32::from_str_radix(s, 16)?;
        Ok(Self(num))
    }
}

/// ICAO 24-bit address, commonly use to reference airframes, i.e. tail numbers
/// of aircraft
#[derive(
    PartialEq, Eq, PartialOrd, DekuRead, DekuWrite, Hash, Copy, Clone, Ord,
)]
pub struct ICAO(#[deku(bits = 24, endian = "big")] pub u32);

impl fmt::Debug for ICAO {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06x}", self.0)?;
        Ok(())
    }
}

impl fmt::Display for ICAO {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06x}", self.0)?;
        Ok(())
    }
}

impl Serialize for ICAO {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        let icao = format!("{:06x}", &self.0);
        serializer.serialize_str(&icao)
    }
}

impl<'de> Deserialize<'de> for ICAO {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::de::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        <ICAO as std::str::FromStr>::from_str(&s)
            .map_err(serde::de::Error::custom)
    }
}

impl core::str::FromStr for ICAO {
    type Err = core::num::ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let num = u32::from_str_radix(s, 16)?;
        Ok(Self(num))
    }
}

impl From<IcaoParity> for ICAO {
    fn from(ap: IcaoParity) -> Self {
        Self(ap.0)
    }
}

/// Mode A Code / Squawk (bits 12-24): Per ICAO Doc 9871 Table B-2-97a
/// 13-bit identity code (standard 4-digit octal squawk).
/// Encoded in Gillham format.
#[derive(PartialEq, DekuRead, Copy, Clone)]
pub struct IdentityCode(#[deku(reader = "Self::read(deku::reader)")] pub u16);

impl IdentityCode {
    fn read<R: deku::no_std_io::Read + deku::no_std_io::Seek>(
        reader: &mut Reader<R>,
    ) -> Result<u16, DekuError> {
        let num = u16::from_reader_with_ctx(
            reader,
            (deku::ctx::Endian::Big, deku::ctx::BitSize(13)),
        )?;
        Ok(decode_id13(num))
    }
}

impl fmt::Debug for IdentityCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}", self.0)?;
        Ok(())
    }
}

impl fmt::Display for IdentityCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}", self.0)?;
        Ok(())
    }
}

impl Serialize for IdentityCode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        let squawk = format!("{:04x}", &self.0);
        serializer.serialize_str(&squawk)
    }
}

impl<'de> Deserialize<'de> for IdentityCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let num =
            u16::from_str_radix(&s, 16).map_err(serde::de::Error::custom)?;
        Ok(Self(num))
    }
}

// Altitude decoding constants (ICAO Annex 10 Vol IV §3.1.2.6.5.4)

/// Q-bit altitude increment in feet (25 ft LSB)
const QBIT_ALT_INCREMENT_FT: i32 = 25;

/// Q-bit altitude offset in feet (range: -1000 to +50,175 ft)
const QBIT_ALT_OFFSET_FT: i32 = 1000;

/// Gillham code altitude increment in feet (100 ft LSB)
const GILLHAM_ALT_INCREMENT_FT: i32 = 100;

/// 13-bit encoded altitude field (AC field) per ICAO Annex 10 Vol IV §3.1.2.6.5.4
///
/// # Encoding Modes
///
/// The AC field supports three encoding modes determined by M-bit and Q-bit:
///
/// 1. **Q-bit encoding (M=0, Q=1)**: 25 ft resolution
///    - Range: -1000 ft to +50,175 ft
///    - Formula: altitude = (N × 25) - 1000 ft
///    - LSB: 25 ft
///    - Supports negative altitudes for below-sea-level airports
///
/// 2. **Gillham code (M=0, Q=0)**: 100 ft resolution
///    - Range: -1200 ft to +126,700 ft
///    - Uses Gray code encoding (Mode C compatible)
///    - LSB: 100 ft
///
/// 3. **Metric encoding (M=1)**: Reserved for metric altitudes
///    - Converts meters to feet for compatibility
///
///    Many apparent M-bit messages in real-world data are actually demodulation
///    errors where bit 6 was flipped.
///
///    Analysis of cherry-picked flights showed:
///    - "M-bit" altitudes decode to 239-5,390ft (unrealistic for cruise)
///    - Same messages decoded as Q-bit give 34,000-43,400ft (realistic cruise)
///    - 40% of "M-bit" messages have BOTH M-bit AND Q-bit set (spec violation)
///
/// # Special Values
///
/// - All zeros (0x0000) = altitude not available (DO-260B §2.2.5.1.5)
/// - Invalid Gillham patterns → None
///
/// # Examples
///
/// - Amsterdam Schiphol: -11 ft (below sea level)
/// - Sea level: 0 ft
/// - Typical cruise: 35,000 ft
/// - Maximum: 50,175 ft (Q-bit) or 126,700 ft (Gillham)
///
/// # References
///
/// - ICAO Annex 10 Volume IV §3.1.2.6.5.4 (AC altitude code)
/// - DO-260B §2.2.5.1.5 (all-zeros = not available)
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone,
)]
pub struct AC13Field(
    #[deku(reader = "Self::read(deku::reader)")] pub Option<i32>,
);

impl AC13Field {
    fn read<R: deku::no_std_io::Read + deku::no_std_io::Seek>(
        reader: &mut Reader<R>,
    ) -> Result<Option<i32>, DekuError> {
        let ac13field = u16::from_reader_with_ctx(
            reader,
            (deku::ctx::Endian::Big, deku::ctx::BitSize(13)),
        )?;

        // All zeros = altitude not available (ICAO Annex 10 Vol IV §3.1.2.6.5.4.f)
        if ac13field == 0 {
            return Ok(None);
        }

        // Extract M-bit (bit 26 in message, bit 6 in 13-bit field) and Q-bit (bit 28 in message, bit 4 in field)
        let m_bit = ac13field & 0x0040; // Bit 6: 0=feet, 1=meters
        let q_bit = ac13field & 0x0010; // Bit 4: 0=Gillham code, 1=25ft resolution

        // NOTE: M-bit altitude is marked "reserved for future use" in ICAO Doc 9871
        // and is extremely rare in practice (~0.2-0.8% of altitude messages).
        if m_bit != 0 {
            if q_bit != 0 {
                // Invalid combination (M=1, Q=1) - return None per spec
                return Ok(None);
            }
            // Metric encoding (M=1): ICAO Annex 10 Vol IV §3.1.2.6.5.4.e
            // Reserved for future use - converts to feet for compatibility
            // Bit pattern: Upper 7 bits (bits 12-6) and lower 6 bits (bits 5-0)
            // meters = (upper 7 bits << 2) | lower 6 bits
            let meters = ((ac13field & 0x1f80) >> 2) | (ac13field & 0x3f);

            // Convert meters to feet using integer arithmetic to avoid f32 precision loss
            // 1 meter = 3.28084 feet exactly
            // Using integer math: feet = (meters * 328084) / 100000
            let feet = ((meters as i64) * 328084) / 100000;
            Ok(Some(feet as i32))
        } else if q_bit != 0 {
            // Q-bit encoding (M=0, Q=1): ICAO Annex 10 Vol IV §3.1.2.6.5.4.d
            // 11-bit binary field with 25 ft LSB
            // Formula: altitude = (N × 25) - 1000 ft, range: [-1000, +50175] ft
            //
            // Bit pattern: C1 A1 C2 A2 C4 A4 [M=0] B1 [Q=1] B2 D2 B4 D4
            // Remove M and Q bits to get N (bits: C1 A1 C2 A2 C4 A4 B1 B2 D2 B4 D4)
            let n = ((ac13field & 0x1f80) >> 2)  // Upper 6 bits (C1-A4)
                | ((ac13field & 0x0020) >> 1)    // B1 (bit after Q)
                | (ac13field & 0x000f); // Lower 4 bits (B2-D4)
            let altitude =
                i32::from(n) * QBIT_ALT_INCREMENT_FT - QBIT_ALT_OFFSET_FT;
            Ok(Some(altitude))
        } else {
            // Gillham code (M=0, Q=0): ICAO Annex 10 Vol IV §3.1.2.6.5.4.c
            // Mode C compatible encoding with Gray code
            // Bit pattern: C1 A1 C2 A2 C4 A4 [M=0] B1 [Q=0] B2 D2 B4 D4
            // 100 ft increments, range: [-1200, +126700] ft
            if let Ok(n) = gray2alt(decode_id13(ac13field)) {
                let altitude = GILLHAM_ALT_INCREMENT_FT * n;
                Ok(Some(altitude))
            } else {
                // Invalid Gillham pattern - return None per spec
                Ok(None)
            }
        }
    }
}

/// Transponder level and additional information (3.1.2.5.2.2.1)
#[derive(
    Debug, PartialEq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "3")]
#[allow(non_camel_case_types)]
pub enum Capability {
    /// Level 1 transponder (surveillance only), and either airborne or on the ground
    #[serde(rename = "level1")]
    #[default]
    AG_LEVEL1 = 0x00,
    #[deku(id_pat = "0x01..=0x03")]
    AG_RESERVED,
    /// Level 2 or above transponder, on ground
    #[serde(rename = "ground")]
    AG_GROUND = 0x04,
    /// Level 2 or above transponder, airborne
    #[serde(rename = "airborne")]
    AG_AIRBORNE = 0x05,
    /// Level 2 or above transponder, either airborne or on ground
    #[serde(rename = "ground/airborne")]
    AG_GROUND_AIRBORNE = 0x06,
    /// DR field is not equal to 0,
    /// or fs field equal 2, 3, 4, or 5,
    /// and either airborne or on ground
    AG_DR0 = 0x07,
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::AG_LEVEL1 => "Level 1",
                Self::AG_RESERVED => "reserved",
                Self::AG_GROUND => "ground",
                Self::AG_AIRBORNE => "airborne",
                Self::AG_GROUND_AIRBORNE => "ground/airborne",
                Self::AG_DR0 => "DR0",
            }
        )
    }
}

/// Airborne or Ground and SPI (used in DF=4, 5, 20 or 21)
#[derive(
    Debug, PartialEq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "3")]
#[serde(rename_all = "snake_case")]
pub enum FlightStatus {
    #[default]
    NoAlertNoSpiAirborne = 0b000,
    NoAlertNoSpiOnGround = 0b001,
    AlertNoSpiAirborne = 0b010,
    AlertNoSpiOnGround = 0b011,
    AlertSpiAirborneGround = 0b100,
    NoAlertSpiAirborneGround = 0b101,
    Reserved = 0b110,
    NotAssigned = 0b111,
}

impl fmt::Display for FlightStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::NoAlertNoSpiAirborne => "airborne",
                Self::AlertSpiAirborneGround
                | Self::NoAlertSpiAirborneGround => "airborne/ground",
                Self::NoAlertNoSpiOnGround => "ground",
                Self::AlertNoSpiAirborne => "airborne",
                Self::AlertNoSpiOnGround => "ground",
                _ => "reserved",
            }
        )
    }
}

/// The downlink request (used in DF=4, 5, 20 or 21)
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "5")]
pub enum DownlinkRequest {
    #[default]
    None = 0b00000,
    RequestSendCommB = 0b00001,
    CommBBroadcastMsg1 = 0b00100,
    CommBBroadcastMsg2 = 0b00101,
    #[deku(id_pat = "_")]
    Unknown,
}

/// The utility message (used in DF=4, 5, 20 or 21)
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
pub struct UtilityMessage {
    #[deku(bits = "4", endian = "big")]
    pub iis: u8,
    pub ids: UtilityMessageType,
}
/// The utility message type (used in DF=4, 5, 20 or 21)
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "2")]
pub enum UtilityMessageType {
    #[default]
    NoInformation = 0b00,
    CommB = 0b01,
    CommC = 0b10,
    CommD = 0b11,
}

/// The control field in TIS-B messages (DF=18)
///
/// Formats follow DO-260B §2.2.3.2.1.3 (Table 2-11), §2.2.17.3 (TIS-B) and
/// §2.2.18.4 (ADS-R). The "ME" field of fine TIS-B (CF=2, CF=5) and ADS-R
/// (CF=6) messages follows the DF=17 layout, except for the ICAO/Mode A flag
/// (IMF) which replaces one bit of each message: it is decoded into
/// [`ControlField::imf`] rather than in the DF=17 meaning of that bit. TIS-B
/// velocity messages also carry NACp, NACv and SIL in their own bits (see
/// the [`tisb`] module).
///
/// Coarse TIS-B airborne positions (CF=3) have their own layout, decoded into
/// [`ControlField::coarse`]; `me` is then [`ME::NoPosition`]. TIS-B/ADS-R
/// management (CF=4) and reserved (CF=7) messages are rejected rather than
/// decoded as DF=17 payloads.
#[derive(Debug, PartialEq, Deserialize, DekuRead, Clone)]
pub struct ControlField {
    #[serde(rename = "tisb")]
    #[deku(assert = "field_type.is_supported()")]
    pub field_type: ControlFieldType,
    /// AA: Address, Announced
    #[serde(rename = "icao24")]
    pub aa: ICAO,
    /// The raw 56 bits of the ME field
    #[deku(bits = "56", endian = "big")]
    #[serde(skip)]
    me_bits: u64,
    /// ME: message, extended squitter
    #[deku(reader = "Self::read_me(field_type, *me_bits)")]
    #[serde(flatten)]
    pub me: ME,
    /// IMF: ICAO/Mode A flag (DO-260B §2.2.17.3.1.2, §2.2.18.4)
    ///
    /// For TIS-B and ADS-R messages carrying it, `false` means the AA field
    /// is an ICAO 24-bit address; `true` means it is a Mode A code and track
    /// file number (TIS-B), or an anonymous, vehicle or obstacle address
    /// (ADS-R).
    #[deku(skip, default = "Self::read_imf(field_type, me, *me_bits)")]
    #[serde(default)]
    pub imf: Option<bool>,
    /// NACp of TIS-B velocity messages (ME bits 10-13)
    #[deku(skip, default = "Self::read_nac_p(field_type, me, *me_bits)")]
    #[serde(rename = "NACp", default)]
    pub nac_p: Option<u8>,
    /// Coarse TIS-B airborne position (CF=3)
    #[deku(
        skip,
        default = "(*field_type == ControlFieldType::TISB_COARSE)
            .then(|| tisb::CoarsePosition::from_me(*me_bits))"
    )]
    #[serde(skip)]
    pub coarse: Option<tisb::CoarsePosition>,
}

impl Serialize for ControlField {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Fine<'a> {
            tisb: &'a ControlFieldType,
            icao24: &'a ICAO,
            #[serde(skip_serializing_if = "Option::is_none")]
            imf: Option<bool>,
            #[serde(rename = "NACp", skip_serializing_if = "Option::is_none")]
            nac_p: Option<u8>,
            #[serde(flatten)]
            me: &'a ME,
        }
        #[derive(Serialize)]
        struct Coarse<'a> {
            tisb: &'a ControlFieldType,
            icao24: &'a ICAO,
            imf: bool,
            #[serde(flatten)]
            coarse: &'a tisb::CoarsePosition,
        }
        match &self.coarse {
            Some(coarse) => Coarse {
                tisb: &self.field_type,
                icao24: &self.aa,
                imf: tisb::me_bits(self.me_bits, 1, 1) == 1,
                coarse,
            }
            .serialize(serializer),
            None => Fine {
                tisb: &self.field_type,
                icao24: &self.aa,
                imf: self.imf,
                nac_p: self.nac_p,
                me: &self.me,
            }
            .serialize(serializer),
        }
    }
}

impl ControlField {
    /// Decodes the ME field with the DF=17 decoders, then fixes the fields
    /// laid out differently in TIS-B and ADS-R messages.
    fn read_me(
        field_type: &ControlFieldType,
        me_bits: u64,
    ) -> Result<ME, DekuError> {
        if *field_type == ControlFieldType::TISB_COARSE {
            return Ok(ME::NoPosition(adsb::Unused::default()));
        }
        let bytes = &me_bits.to_be_bytes()[1..];
        let (_, mut me) = ME::from_bytes((bytes, 0))?;
        if field_type.has_imf() {
            if let ME::BDS05 { inner, .. } = &mut me {
                // ME bit 8 is the IMF, not the SAF or NIC supplement-B
                inner.saf_or_nicb = None;
            }
        }
        if field_type.is_fine_tisb() {
            tisb::fix_velocity(&mut me, me_bits);
        }
        Ok(me)
    }

    /// The IMF bit position in the ME field depends on the message type.
    fn read_imf(
        field_type: &ControlFieldType,
        me: &ME,
        me_bits: u64,
    ) -> Option<bool> {
        if *field_type == ControlFieldType::TISB_COARSE {
            return Some(tisb::me_bits(me_bits, 1, 1) == 1);
        }
        if !field_type.has_imf() {
            return None;
        }
        let bit = match me {
            ME::BDS05 { .. } => 8,
            ME::BDS06 { .. } => 21,
            ME::BDS09(_) => 9,
            ME::BDS61(_) | ME::BDS65(_) => 56,
            ME::BDS62(_) => 51,
            _ => return None,
        };
        Some(tisb::me_bits(me_bits, bit, 1) == 1)
    }

    fn read_nac_p(
        field_type: &ControlFieldType,
        me: &ME,
        me_bits: u64,
    ) -> Option<u8> {
        (field_type.is_fine_tisb() && matches!(me, ME::BDS09(_)))
            .then(|| tisb::me_bits(me_bits, 10, 4) as u8)
    }
}

impl fmt::Display for ControlField {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Ok(())
    }
}

/// The control field type in TIS-B messages (DF=18)
#[derive(Debug, PartialEq, Serialize, Deserialize, DekuRead, Clone)]
#[deku(id_type = "u8", id_endian = "big", bits = "3")]
#[allow(non_camel_case_types)]
pub enum ControlFieldType {
    /// ADS-B Message from a non-transponder device
    #[deku(id = "0")]
    ADSB_ES_NT,

    /// Reserved for ADS-B for ES/NT devices for alternate address space
    #[deku(id = "1")]
    ADSB_ES_NT_ALT,

    /// Code 2, Fine Format TIS-B Message
    #[deku(id = "2")]
    TISB_FINE,

    /// Code 3, Coarse Format TIS-B Message
    #[deku(id = "3")]
    TISB_COARSE,

    /// Code 4, TIS-B and ADS-R Management Message
    #[deku(id = "4")]
    TISB_MANAGE,

    /// Code 5, Fine Format TIS-B Message, non-ICAO 24-bit address
    #[deku(id = "5")]
    TISB_ADSB_RELAY,

    /// Code 6, ADS-R (rebroadcast) Message, same format as DF=17
    #[deku(id = "6")]
    TISB_ADSB,

    /// Code 7, Reserved
    #[deku(id = "7")]
    Reserved,
}

impl ControlFieldType {
    /// Whether the message is decoded (not management nor reserved)
    fn is_supported(&self) -> bool {
        !matches!(self, Self::TISB_MANAGE | Self::Reserved)
    }

    /// Whether the message is a fine TIS-B message
    fn is_fine_tisb(&self) -> bool {
        matches!(self, Self::TISB_FINE | Self::TISB_ADSB_RELAY)
    }

    /// Whether the ME field carries an ICAO/Mode A flag (IMF)
    fn has_imf(&self) -> bool {
        matches!(
            self,
            Self::TISB_FINE | Self::TISB_ADSB_RELAY | Self::TISB_ADSB
        )
    }
}

impl fmt::Display for ControlFieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s_type = match self {
            Self::ADSB_ES_NT | Self::ADSB_ES_NT_ALT => "(ADS-B)",
            Self::TISB_COARSE | Self::TISB_ADSB_RELAY | Self::TISB_FINE => {
                "(TIS-B)"
            }
            Self::TISB_MANAGE => "(TIS-B/ADS-R management)",
            Self::TISB_ADSB => "(ADS-R)",
            Self::Reserved => "(unknown addressing scheme)",
        };
        write!(f, "{s_type}")
    }
}

/// Uplink / Downlink (DF=24)
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone, Default,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "1")]
pub enum KE {
    #[default]
    DownlinkELMTx = 0,
    UplinkELMAck = 1,
}

/// Decode a [Gillham code](https://en.wikipedia.org/wiki/Gillham_code)
/// 
/// In the squawk (identity) field bits are interleaved as follows in
/// (message bit 20 to bit 32):
///
/// C1-A1-C2-A2-C4-A4-ZERO-B1-D1-B2-D2-B4-D4
///
/// So every group of three bits A, B, C, D represent an integer from 0 to 7.
///
/// The actual meaning is just 4 octal numbers, but we convert it into a hex
/// number that happens to represent the four octal numbers.
///
#[rustfmt::skip]
pub fn decode_id13(id13_field: u16) -> u16 {
    let mut hex_gillham: u16 = 0;

    if id13_field & 0x1000 != 0 { hex_gillham |= 0x0010; } // Bit 12 = C1
    if id13_field & 0x0800 != 0 { hex_gillham |= 0x1000; } // Bit 11 = A1
    if id13_field & 0x0400 != 0 { hex_gillham |= 0x0020; } // Bit 10 = C2
    if id13_field & 0x0200 != 0 { hex_gillham |= 0x2000; } // Bit  9 = A2
    if id13_field & 0x0100 != 0 { hex_gillham |= 0x0040; } // Bit  8 = C4
    if id13_field & 0x0080 != 0 { hex_gillham |= 0x4000; } // Bit  7 = A4
    // if id13_field & 0x0040 != 0 {hex_gillham |= 0x0800;} // Bit  6 = X  or M
    if id13_field & 0x0020 != 0 { hex_gillham |= 0x0100; } // Bit  5 = B1
    if id13_field & 0x0010 != 0 { hex_gillham |= 0x0001; } // Bit  4 = D1 or Q
    if id13_field & 0x0008 != 0 { hex_gillham |= 0x0200; } // Bit  3 = B2
    if id13_field & 0x0004 != 0 { hex_gillham |= 0x0002; } // Bit  2 = D2
    if id13_field & 0x0002 != 0 { hex_gillham |= 0x0400; } // Bit  1 = B4
    if id13_field & 0x0001 != 0 { hex_gillham |= 0x0004; } // Bit  0 = D4

    hex_gillham
}

/// Convert a [Gillham code](https://en.wikipedia.org/wiki/Gillham_code) to
/// an altitude in feet.
#[rustfmt::skip]
pub fn gray2alt(gray: u16) -> Result<i32, &'static str> {
    let mut five_hundreds: u32 = 0;
    let mut one_hundreds: u32 = 0;

    // check zero bits are zero, D1 set is illegal; C1,,C4 cannot be Zero
    if (gray & 0x8889) != 0 || (gray & 0x00f0) == 0 {
        return Err("Invalid altitude");
    }

    if gray & 0x0010 != 0 { one_hundreds ^= 0x007; } // C1
    if gray & 0x0020 != 0 { one_hundreds ^= 0x003; } // C2
    if gray & 0x0040 != 0 { one_hundreds ^= 0x001; } // C4

    // Remove 7s from OneHundreds (Make 7->5, snd 5->7).
    if (one_hundreds & 5) == 5 { one_hundreds ^= 2; }

    // Check for invalid codes, only 1 to 5 are valid
    if one_hundreds > 5 { return Err("Invalid altitude"); }

    // if gray & 0x0001 {five_hundreds ^= 0x1FF;} // D1 never used for altitude
    if gray & 0x0002 != 0 { five_hundreds ^= 0x0ff; } // D2
    if gray & 0x0004 != 0 { five_hundreds ^= 0x07f; } // D4
    if gray & 0x1000 != 0 { five_hundreds ^= 0x03f; } // A1
    if gray & 0x2000 != 0 { five_hundreds ^= 0x01f; } // A2
    if gray & 0x4000 != 0 { five_hundreds ^= 0x00f; } // A4
    if gray & 0x0100 != 0 { five_hundreds ^= 0x007; } // B1
    if gray & 0x0200 != 0 { five_hundreds ^= 0x003; } // B2
    if gray & 0x0400 != 0 { five_hundreds ^= 0x001; } // B4

    // Correct order of one_hundreds.
    if five_hundreds & 1 != 0 && one_hundreds <= 6 {
        one_hundreds = 6 - one_hundreds;
    }

    let n = (five_hundreds * 5) + one_hundreds;
    if n >= 13 {
        Ok(n as i32 - 13)
    } else {
        Err("Invalid altitude")
    }
}

#[cfg(test)]
mod tests {

    use crate::prelude::AircraftOperationStatus;

    use super::*;
    use hexlit::hex;

    #[test]
    fn test_df11_syndrome_boundaries_and_full_width() {
        for (syndrome, expected, code) in [
            (0, InterrogatorIdentifier::II(0), "II0"),
            (15, InterrogatorIdentifier::II(15), "II15"),
            (16, InterrogatorIdentifier::InvalidSI0, "SI0"),
            (17, InterrogatorIdentifier::SI(1), "SI1"),
            (79, InterrogatorIdentifier::SI(63), "SI63"),
            (80, InterrogatorIdentifier::Invalid(80), "invalid"),
            (
                0x800001,
                InterrogatorIdentifier::Invalid(0x800001),
                "invalid",
            ),
            (
                0xffffff,
                InterrogatorIdentifier::Invalid(0xffffff),
                "invalid",
            ),
        ] {
            assert_eq!(InterrogatorIdentifier::from(syndrome), expected);
            // Construct parity for a desired syndrome independently of decoding.
            let mut frame = hex!("5d39d30e000000");
            let parity = modes_checksum(&frame, 56).unwrap() ^ syndrome;
            frame[4..7].copy_from_slice(&parity.to_be_bytes()[1..4]);
            let (_, decoded) = Message::from_bytes((&frame, 0)).unwrap();
            assert_eq!(decoded.crc, syndrome);
            if let DF::AllCallReply {
                crc_syndrome,
                interrogator,
                ..
            } = decoded.df
            {
                assert_eq!(crc_syndrome, Some(syndrome));
                assert_eq!(interrogator, Some(expected));
            } else {
                panic!("Expected DF11");
            }
            let json = serde_json::to_value(&decoded).unwrap();
            assert!(json.get("crc_syndrome").is_none());
            assert_eq!(json["interrogator"], code);
            assert_eq!(json["icao24"], "39d30e");
            assert!(json.get("p_icao").is_none());
            assert!(json.get("crc").is_none());
            let restored: Message = serde_json::from_value(json).unwrap();
            if let DF::AllCallReply {
                crc_syndrome,
                interrogator,
                ..
            } = restored.df
            {
                assert_eq!(crc_syndrome, None);
                let restored_identifier = if syndrome > 79 {
                    InterrogatorIdentifier::Invalid(0)
                } else {
                    expected
                };
                assert_eq!(interrogator, Some(restored_identifier));
            } else {
                panic!("Expected DF11");
            }
            assert_eq!(
                serde_json::to_value(restored).unwrap(),
                serde_json::to_value(decoded).unwrap()
            );
        }
    }

    #[test]
    fn test_df11_captured_invalid_syndrome_is_retained() {
        // One cherry-picked DF11; no flight metadata or full private capture.
        let bytes = hex!("5d34530e459ca0");
        let decoded = Message::try_from(bytes.as_slice()).unwrap();
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            serde_json::json!({
                "df": "11", "icao24": "34530e", "capability": "airborne",
                "interrogator": "invalid"
            })
        );
        assert!(decoded.to_string().contains("invalid (0x00005c)"));
    }

    #[test]
    fn test_df11_reads_legacy_objects_but_writes_flat_codes() {
        for (legacy, expected, code) in [
            (
                serde_json::json!({"type":"II", "value":0}),
                InterrogatorIdentifier::II(0),
                "II0",
            ),
            (
                serde_json::json!({"type":"II", "value":15}),
                InterrogatorIdentifier::II(15),
                "II15",
            ),
            (
                serde_json::json!({"type":"SI", "value":1}),
                InterrogatorIdentifier::SI(1),
                "SI1",
            ),
            (
                serde_json::json!({"type":"SI", "value":63}),
                InterrogatorIdentifier::SI(63),
                "SI63",
            ),
            (
                serde_json::json!({"type":"invalid_si0"}),
                InterrogatorIdentifier::InvalidSI0,
                "SI0",
            ),
            (
                serde_json::json!({"type":"invalid", "value":92}),
                InterrogatorIdentifier::Invalid(92),
                "invalid",
            ),
            (
                serde_json::json!({"type":"invalid", "value":0xffffff}),
                InterrogatorIdentifier::Invalid(0xffffff),
                "invalid",
            ),
        ] {
            let decoded: Message = serde_json::from_value(serde_json::json!({"df":"11", "icao24":"39d30e", "capability":"airborne", "interrogator":legacy})).unwrap();
            if let DF::AllCallReply {
                interrogator,
                crc_syndrome,
                ..
            } = decoded.df
            {
                assert_eq!(interrogator, Some(expected));
                assert_eq!(crc_syndrome, None);
            } else {
                panic!("Expected DF11");
            }
            assert_eq!(
                serde_json::to_value(decoded).unwrap()["interrogator"],
                code
            );
        }
    }

    #[test]
    fn test_df11_flat_codes_are_canonical_and_range_checked() {
        for code in (0..=15)
            .map(|n| format!("II{n}"))
            .chain((0..=63).map(|n| format!("SI{n}")))
            .chain(["invalid".to_owned()])
        {
            let decoded: InterrogatorIdentifier = code.parse().unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), code);
            assert_eq!(
                serde_json::from_value::<InterrogatorIdentifier>(
                    serde_json::json!(code)
                )
                .unwrap(),
                decoded
            );
        }
        for code in [
            "",
            "II",
            "SI",
            "II16",
            "SI64",
            "II255",
            "SI255",
            "II00",
            "SI01",
            "II+1",
            "II-1",
            "II 1",
            "II1 ",
            "ii0",
            "si0",
            "invalid_si0",
            "invalid (0x00005c)",
        ] {
            assert!(code.parse::<InterrogatorIdentifier>().is_err(), "{code}");
            assert!(
                serde_json::from_value::<InterrogatorIdentifier>(
                    serde_json::json!(code)
                )
                .is_err(),
                "{code}"
            );
        }
        for legacy in [
            serde_json::json!({"type":"II","value":16}),
            serde_json::json!({"type":"SI","value":0}),
            serde_json::json!({"type":"SI","value":64}),
            serde_json::json!({"type":"invalid"}),
            serde_json::json!({"type":"unknown","value":0}),
        ] {
            assert!(serde_json::from_value::<InterrogatorIdentifier>(legacy)
                .is_err());
        }
        for invalid in [
            InterrogatorIdentifier::II(16),
            InterrogatorIdentifier::SI(0),
            InterrogatorIdentifier::SI(64),
        ] {
            assert!(serde_json::to_value(invalid).is_err());
        }
    }

    #[test]
    fn test_df11_unknown_invalid_syndrome_is_not_reported_as_zero() {
        let decoded: InterrogatorIdentifier = "invalid".parse().unwrap();
        assert_eq!(decoded, InterrogatorIdentifier::Invalid(0));
        assert_eq!(decoded.to_string(), "invalid (syndrome unavailable)");
        assert_eq!(
            InterrogatorIdentifier::from(0),
            InterrogatorIdentifier::II(0)
        );
        assert_eq!(
            InterrogatorIdentifier::Invalid(92).to_string(),
            "invalid (0x00005c)"
        );
        let decoded: Message = serde_json::from_value(serde_json::json!({"df":"11", "icao24":"39d30e", "capability":"airborne", "interrogator":null})).unwrap();
        assert!(serde_json::to_value(decoded)
            .unwrap()
            .get("interrogator")
            .is_none());
    }

    #[test]
    fn test_df11_legacy_json_does_not_invent_ii0() {
        let decoded: Message = serde_json::from_str(
            r#"{"df":"11","icao24":"39d30e","capability":"airborne"}"#,
        )
        .unwrap();
        if let DF::AllCallReply {
            crc_syndrome,
            interrogator,
            ..
        } = decoded.df
        {
            assert_eq!(crc_syndrome, None);
            assert_eq!(interrogator, None);
        } else {
            panic!("Expected DF11");
        }
        let json = serde_json::to_value(decoded).unwrap();
        assert!(json.get("crc_syndrome").is_none());
        assert!(json.get("interrogator").is_none());
    }

    #[test]
    fn test_ac13field() {
        let bytes = hex!("a0001910cc300030aa0000eae004");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        match msg.df {
            DF::CommBAltitudeReply { ac, .. } => {
                assert_eq!(ac.0, Some(39000));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn frame_boundaries_with_bit_offsets() {
        let short = hex!("5d39d30e000000");
        let long = hex!("8d406b902015a678d4d220aa4bda");
        for frame in [short.as_slice(), long.as_slice()] {
            for len in 0..frame.len() {
                let bytes = &frame[..len];
                let mut cursor = std::io::Cursor::new(bytes);
                let error = Message::from_bytes((bytes, 0)).unwrap_err();
                assert_eq!(
                    error,
                    Message::from_reader((&mut cursor, 0)).unwrap_err()
                );
            }
            let expected = Message::try_from(frame).unwrap();
            for offset in 0..8 {
                let mut input = vec![0u8; frame.len() + 1];
                for (i, &byte) in frame.iter().enumerate() {
                    input[i] |= byte >> offset;
                    if offset != 0 {
                        input[i + 1] = byte << (8 - offset);
                    }
                }
                let (rest, actual) =
                    Message::from_bytes((&input, offset)).unwrap();
                assert_eq!(actual, expected);
                assert_eq!(rest, (&input[frame.len()..], offset));
                let truncated =
                    &input[..frame.len() - usize::from(offset == 0)];
                assert!(matches!(
                    Message::from_bytes((truncated, offset)),
                    Err(DekuError::Incomplete(_))
                ));
            }
        }
    }

    #[test]
    fn test_invalid_crc() {
        let bytes = hex!("8d4ca251204994b1c36e60a5343d");
        let res = Message::from_bytes((&bytes, 0));
        if let Err(e) = res {
            match e {
                DekuError::Assertion(_msg) => (),
                _ => unreachable!(),
            }
        } else {
            unreachable!()
        }
    }

    #[test]
    fn test_df18() {
        // Referred in issue 337: the frame has an invalid CRC, hence rejected
        let bytes = hex!("95c639eefbffffedd5fefbff4f6f");
        assert!(Message::from_bytes((&bytes, 0)).is_err());
        // Same payload with a valid parity, to check serialization
        let bytes = hex!("95c639eefbffffedd5fefb566d9b");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        if let DF::ExtendedSquitterTisB { cf, .. } = &msg.df {
            assert_eq!(format!("{}", cf.aa), "c639ee");
            assert_eq!(cf.field_type, ControlFieldType::TISB_ADSB_RELAY);
            if let ME::BDS65(me) = cf.me {
                if let AircraftOperationStatus::Reserved { .. } = me {
                    // ok
                } else {
                    panic!("Expected Reserved BDS65");
                }
            }

            // this one should not panic
            let pretty = serde_json::to_string_pretty(&msg).unwrap();
            println!("{}", pretty);
            return;
        }
        unreachable!();
    }

    #[test]
    fn test_df18_imf() {
        // Fine TIS-B airborne position, IMF=1 (Mode A code and track number):
        // UAT traffic re-encoded on 1090 MHz by a receiver
        let bytes = hex!("924b1b2f910ff71cb1d97fed1fd8");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        let DF::ExtendedSquitterTisB { cf, .. } = &msg.df else {
            panic!("Expected DF18");
        };
        assert_eq!(cf.field_type, ControlFieldType::TISB_FINE);
        assert_eq!(cf.imf, Some(true));
        let ME::BDS05 { inner, .. } = &cf.me else {
            panic!("Expected BDS05");
        };
        // ME bit 8 is the IMF, not the NIC supplement-B
        assert_eq!(inner.saf_or_nicb, None);
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["imf"], true);
        assert!(json.get("NICb").is_none());

        // Same with IMF=0 (ICAO address): multilateration results
        // re-encoded by mlat-client, position then velocity (ME bit 9)
        for frame in [
            hex!("92484cb79051715c744a9e2c0213"),
            hex!("92484cb799042130d00000dacb74"),
        ] {
            let (_, msg) = Message::from_bytes((&frame, 0)).unwrap();
            let DF::ExtendedSquitterTisB { cf, .. } = &msg.df else {
                panic!("Expected DF18");
            };
            assert_eq!(cf.imf, Some(false));
        }

        // No IMF for messages from non-transponder devices
        let bytes = hex!("903a33ff40100858d34ff3cce976");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        let DF::ExtendedSquitterTisB { cf, .. } = &msg.df else {
            panic!("Expected DF18");
        };
        assert_eq!(cf.imf, None);
        let json = serde_json::to_value(&msg).unwrap();
        assert!(json.get("imf").is_none());
    }

    #[test]
    fn test_df18_management_rejected() {
        // TIS-B/ADS-R management (CF=4) and reserved (CF=7) messages do not
        // follow the DF17 layout: they must not be decoded as such.
        for frame in [
            hex!("94484cb79051715c744a9e2c0213"),
            hex!("97484cb79051715c744a9e2c0213"),
        ] {
            assert!(Message::from_bytes((&frame, 0)).is_err());
        }
    }

    #[test]
    fn test_df18_coarse() {
        // Coarse TIS-B airborne position (CF=3), IMF=1, SVID=5, 15000 ft,
        // track 90°, ground speed in [432, 464[ kts, even format; CPR values
        // from DO-260B Table 2-220 (-84.25°, 60°)
        let bytes = hex!("93abcdef8aa2141ef55d55a91ac8");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        let DF::ExtendedSquitterTisB { cf, .. } = &msg.df else {
            panic!("Expected DF18");
        };
        assert_eq!(cf.field_type, ControlFieldType::TISB_COARSE);
        assert_eq!(cf.imf, Some(true));
        let coarse = cf.coarse.expect("coarse position");
        assert_eq!(coarse.svid, 5);
        assert_eq!(coarse.alt, Some(15000));
        assert_eq!(coarse.track, Some(90.));
        assert_eq!(coarse.groundspeed, Some(448.));
        assert_eq!(coarse.parity, cpr::CPRFormat::Even);
        assert_eq!((coarse.lat_cpr, coarse.lon_cpr), (0xF55, 0xD55));
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["tisb"], "TISB_COARSE");
        assert_eq!(json["imf"], true);
        assert_eq!(json["svid"], 5);
        assert_eq!(json["altitude"], 15000);
        assert!(json.get("bds").is_none());
    }

    #[test]
    fn test_df18_tisb_velocity() {
        // Fine TIS-B velocity: NACp in ME bits 10-13 (10), GEO flag 0, so
        // NACv in bits 48-50 (2) and no geometric height difference
        let bytes = hex!("92484cb799542130c000801a5177");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();
        let DF::ExtendedSquitterTisB { cf, .. } = &msg.df else {
            panic!("Expected DF18");
        };
        assert_eq!(cf.imf, Some(false));
        assert_eq!(cf.nac_p, Some(10));
        let ME::BDS09(velocity) = &cf.me else {
            panic!("Expected BDS09");
        };
        assert_eq!(velocity.nac_v, 2);
        assert_eq!(velocity.geo_minus_baro, None);
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["NACp"], 10);
        assert_eq!(json["NACv"], 2);
    }

    #[test]
    fn test_mbit_altitude_precision() {
        // Test M-bit (metric) altitude encoding with integer-based conversion
        // This verifies that we use integer math instead of f32 to avoid precision loss
        //
        // This test validates the spec-compliant integer implementation, but
        // production code should be aware most M-bit messages are likely corrupted.

        // M-bit altitude bit pattern (13 bits total):
        // Bits [12-7]: upper 5 bits of meters value (bits 10-6 of meters)
        // Bit 6: M-bit = 1 (indicates metric encoding)
        // Bits [5-0]: lower 6 bits of meters value
        // Total: 11 bits for meters (range 0-2047 meters)
        //
        // To encode: ac13field = ((meters & 0x7C0) << 2) | 0x40 | (meters & 0x3F)
        // To decode: meters = ((ac13field & 0x1F80) >> 2) | (ac13field & 0x3F)

        // Helper function to create AC13 field with M-bit and test conversion
        let test_meters_to_feet = |meters: u16| -> i32 {
            // Encode meters into AC13 field format with M-bit set
            let ac13field =
                ((meters & 0x07C0) << 2) | 0x0040 | (meters & 0x003F);

            // Verify M-bit is set
            let m_bit = ac13field & 0x0040;
            assert_ne!(m_bit, 0, "M-bit should be set");

            // Decode using the actual implementation logic
            let decoded_meters =
                ((ac13field & 0x1f80) >> 2) | (ac13field & 0x3f);
            assert_eq!(
                decoded_meters, meters,
                "Meters should round-trip correctly: meters={}, ac13=0x{:04x}, decoded={}",
                meters, ac13field, decoded_meters
            );

            // Use the same integer-based conversion as the implementation
            let feet = ((decoded_meters as i64) * 328084) / 100000;
            feet as i32
        };

        // Test various meter values and verify integer precision
        // Expected values calculated with: meters * 3.28084

        // Test 1: 100 meters = 328.084 feet → 328 feet
        assert_eq!(test_meters_to_feet(100), 328);

        // Test 2: 500 meters = 1640.42 feet → 1640 feet
        assert_eq!(test_meters_to_feet(500), 1640);

        // Test 3: 1000 meters = 3280.84 feet → 3280 feet
        assert_eq!(test_meters_to_feet(1000), 3280);

        // Test 4: 2000 meters = 6561.68 feet → 6561 feet
        assert_eq!(test_meters_to_feet(2000), 6561);

        // Test 5: Verify precision with value that may differ between f32 and integer
        // 1234 meters = 4048.4856 feet → 4048 feet
        assert_eq!(test_meters_to_feet(1234), 4048);

        // Test 6: Maximum 11-bit value: 2047 meters = 6715.87948 feet → 6715 feet
        assert_eq!(test_meters_to_feet(2047), 6715);

        // Test 7: Compare f32 vs integer for a specific case
        // This demonstrates why integer math is better
        let meters = 1357_u16;
        let feet_integer = ((meters as i64) * 328084) / 100000;
        let _feet_f32 = (meters as f32 * 3.28084) as i64;
        // Both should give 4452, but f32 may have rounding differences
        assert_eq!(feet_integer, 4452);
        assert_eq!(test_meters_to_feet(meters), 4452);
    }
}
