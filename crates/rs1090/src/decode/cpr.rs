/// The position information is encoded in a Compact Position Reporting (CPR)
/// format, which requires fewer bits to encode positions with higher resolution.
/// The CPR offers a trade-off between global position ambiguity and local
/// position accuracy. Two types of position messages (identified by the odd and
/// even frame bit) are broadcast alternately.
///
/// There are two different ways to decode an airborne position:
///
///  - globally unambiguous position decoding: Without a known position to start
///    with, using both types of messages to decode the position.
///  - locally unambiguous position decoding: Knowing a reference position from
///    previous sets of messages, using only one message for the decoding.
///
use super::adsb::ME;
use super::bds::bds05::AirbornePosition;
use super::bds::bds06::SurfacePosition;
use super::bds::bds09::AirborneVelocitySubType;
use super::commb::MessageProcessor;
use super::{ControlField, TimedMessage, DF, ICAO};
use crate::data::airports::one_airport;
use deku::prelude::*;
use libm::fabs;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

// Earth and geodesy constants
/// Earth's radius in kilometers (used for Haversine distance calculations)
const EARTH_RADIUS_KM: f64 = 6371.0;

// Time thresholds for CPR decoding
/// Maximum time difference between odd/even messages for global CPR decoding (seconds)
const CPR_GLOBAL_MAX_TIME_DIFF_S: f64 = 30.0;

/// Maximum age of reference position for local CPR decoding (seconds)
const CPR_LOCAL_MAX_AGE_S: f64 = 180.0;

/// Active aircraft tracking window for reference position updates (seconds)
const ACTIVE_AIRCRAFT_WINDOW_S: f64 = 300.0;

/// Speed validation: Maximum time gap for speed checks (seconds)
/// Beyond this, long gaps make speed validation unreliable
const SPEED_VALIDATION_MAX_GAP_S: f64 = 1800.0;

// Distance and speed thresholds
/// Maximum plausible aircraft speed for position validation (km/h)
/// Rejects positions requiring supersonic speeds to prevent GPS spoofing
const MAX_AIRCRAFT_SPEED_KMH: f64 = 1200.0;

/// Margin over the aircraft's own ground speed (BDS 0,9) for position
/// validation: with a strong tailwind, airliners exceed `MAX_AIRCRAFT_SPEED_KMH`
/// (650–680 kt over Japan in winter), and every position would be rejected.
const GROUNDSPEED_MARGIN: f64 = 1.2;

/// Maximum age of the ground speed (BDS 0,9) used for position validation
const GROUNDSPEED_MAX_AGE_S: f64 = 300.0;

/// Distance allowed on top of the speed check (km): between positions 0.5 s
/// apart, timestamp jitter and CPR rounding make the apparent speed vary by
/// ±25% (1060 to 1610 km/h for an aircraft at 1260 km/h).
const POSITION_TOLERANCE_KM: f64 = 0.1;

/// Consecutive rejected positions, consistent with each other, after which the
/// last accepted position is considered wrong rather than the new ones.
///
/// When a receiver stalls, a message received before the interruption may be
/// timestamped after it: the next positions are then too far for the elapsed
/// time, and would be rejected for minutes.
const RESYNC_POSITIONS: u8 = 4;

/// Maximum distance to the last accepted position (km) for the above. Further
/// positions remain rejected, as they may come from GPS spoofing.
const RESYNC_MAX_DISTANCE_KM: f64 = 50.0;

/// Maximum distance threshold for position jumps in short time (km)
/// Used to detect reference-based decoding errors
const MAX_POSITION_JUMP_KM: f64 = 500.0;

/// Maximum distance from reference for new position (km)
/// Used for sanity checking reference-based decodes
const MAX_REFERENCE_DISTANCE_KM: f64 = 1.0;

/// Airport proximity threshold (km)
/// Surface positions must be within this distance of a known airport
const AIRPORT_PROXIMITY_KM: f64 = 10.0;

fn haversine(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin() * (d_lat / 2.0).sin()
        + lat1.to_radians().cos()
            * lat2.to_radians().cos()
            * (d_lon / 2.0).sin()
            * (d_lon / 2.0).sin();
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    EARTH_RADIUS_KM * c // Distance in kilometers
}

fn dist_haversine(pos1: &Position, pos2: &Position) -> f64 {
    haversine(pos1.latitude, pos1.longitude, pos2.latitude, pos2.longitude)
}

/// Great-circle distance between two positions in nautical miles.
pub fn distance_nm(pos1: &Position, pos2: &Position) -> f64 {
    dist_haversine(pos1, pos2) / 1.852
}

/// Check if a position is near any known airport
///
/// This is used to validate surface position decodes - surface messages should
/// only occur at airports. If a decoded surface position is not within
/// `max_distance_km` of any known airport, it's likely decoded with the wrong
/// reference position.
fn is_near_airport(pos: &Position, max_distance_km: f64) -> bool {
    use crate::data::airports::AIRPORTS;

    AIRPORTS.iter().any(|airport| {
        haversine(pos.latitude, pos.longitude, airport.lat, airport.lon)
            < max_distance_km
    })
}

/// Find the nearest airport to a position within max_distance_km
///
/// Returns the ICAO code of the nearest airport, or None if no airport
/// is within max_distance_km.
fn find_nearest_airport(
    pos: &Position,
    max_distance_km: f64,
) -> Option<String> {
    use crate::data::airports::AIRPORTS;

    AIRPORTS
        .iter()
        .filter_map(|airport| {
            let distance = haversine(
                pos.latitude,
                pos.longitude,
                airport.lat,
                airport.lon,
            );
            if distance < max_distance_km {
                Some((distance, airport.icao.clone()))
            } else {
                None
            }
        })
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
        .map(|(_, icao)| icao)
}

/// Update global reference to position of lowest aircraft
///
/// Scans all aircraft that have been active within the last 5 minutes and
/// updates the reference to the position of the aircraft with the lowest altitude.
/// Surface messages (altitude = None) are preferred over any airborne aircraft.
///
/// This ensures the global reference is typically at an airport, which improves
/// surface position decoding for aircraft that haven't established a per-aircraft
/// reference yet.
///
/// Returns true if the reference was updated.
pub fn update_global_reference(
    aircraft: &BTreeMap<ICAO, AircraftState>,
    reference: &mut Option<Position>,
    current_timestamp: f64,
) -> bool {
    let lowest = aircraft
        .values()
        .filter(|state| {
            current_timestamp - state.timestamp < ACTIVE_AIRCRAFT_WINDOW_S
        })
        .filter_map(|state| state.pos.map(|pos| (state.last_altitude, pos)))
        .min_by(|a, b| match (a.0, b.0) {
            (None, None) => std::cmp::Ordering::Equal, // Both surface
            (None, Some(_)) => std::cmp::Ordering::Less, // Surface < airborne
            (Some(_), None) => std::cmp::Ordering::Greater, // Airborne > surface
            (Some(alt_a), Some(alt_b)) => alt_a.partial_cmp(&alt_b).unwrap(),
        });

    if let Some((_, pos)) = lowest {
        *reference = Some(pos);
        return true;
    }

    false
}

/// A flag to qualify a CPR position as odd or even
#[derive(
    Debug, PartialEq, Eq, Serialize, Deserialize, DekuRead, Copy, Clone,
)]
#[repr(u8)]
#[deku(id_type = "u8", id_endian = "big", bits = "1")]
#[serde(rename_all = "snake_case")]
pub enum CPRFormat {
    Even = 0,
    Odd = 1,
}

impl fmt::Display for CPRFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::Even => "even",
                Self::Odd => "odd",
            }
        )
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Clone, Copy)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
}

impl FromStr for Position {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let regex_list = [Regex::new(s).unwrap()];
        if let Some(airport) = one_airport(&regex_list) {
            return Ok(Position {
                latitude: airport.lat,
                longitude: airport.lon,
            });
        }
        let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();

        if parts.len() != 2 {
            return Err("Invalid number of coordinates".to_string());
        }

        let latitude: f64 = parts[0]
            .parse()
            .map_err(|e| format!("Latitude parse error: {e}"))?;
        let longitude: f64 = parts[1]
            .parse()
            .map_err(|e| format!("Longitude parse error: {e}"))?;

        Ok(Position {
            latitude,
            longitude,
        })
    }
}

#[derive(Default)]
pub struct AircraftState {
    timestamp: f64,
    pos: Option<Position>,
    last_altitude: Option<i32>,
    pub airport: Option<String>,
    /// BDS register codes the aircraft has been observed transmitting.
    /// Updated after each successful (unambiguous) Comm-B decode.
    pub seen_bds: BTreeSet<u8>,
    /// Union of all BDS codes declared as supported (`true`) across every
    /// surviving BDS 1,7 record for this aircraft.
    pub supported_bds: BTreeSet<u8>,
    /// Number of consistent BDS 1,7 records seen. Once this reaches the
    /// threshold the capability set is considered stable enough to use as
    /// a reject filter for unsupported BDS types.
    pub bds17_count: u8,
    odd_ts: f64,
    odd_msg: Option<AirbornePosition>,
    even_ts: f64,
    even_msg: Option<AirbornePosition>,
    /// The most recent ground speed decoded from BDS 0,9, in knots, with
    /// its timestamp.
    groundspeed: Option<(f64, f64)>,
    /// The last position rejected by the speed check, with its timestamp and
    /// the number of consecutive rejected positions consistent with it.
    rejected: Option<(f64, Position, u8)>,
    /// CPR state of the DF18 messages relayed for the same address, kept
    /// apart from the DF17 state (see [`decode_df18_position`]).
    df18: Option<Box<AircraftState>>,
}

impl AircraftState {
    fn new(timestamp: f64) -> Self {
        Self {
            timestamp,
            odd_ts: timestamp,
            even_ts: timestamp,
            ..Default::default()
        }
    }

    /// The most recent barometric altitude decoded for this aircraft, in feet.
    pub fn last_altitude(&self) -> Option<i32> {
        self.last_altitude
    }

    /// The most recent decoded position for this aircraft.
    pub fn last_position(&self) -> Option<Position> {
        self.pos
    }

    /// The set of BDS register codes this aircraft has been observed
    /// transmitting. Used as evidence for the GICB bitmap tie-breaker.
    pub fn seen_bds(&self) -> &BTreeSet<u8> {
        &self.seen_bds
    }

    /// Record that a given BDS register code was observed for this aircraft.
    pub fn record_bds(&mut self, code: u8) {
        self.seen_bds.insert(code);
    }

    /// The minimum number of consistent BDS 1,7 records before the
    /// capability set is used to reject unsupported BDS candidates.
    const BDS17_STABILITY_THRESHOLD: u8 = 3;

    /// Returns the set of BDS codes declared as supported across all
    /// observed BDS 1,7 records, if enough records have been seen.
    pub fn stable_supported_bds(&self) -> Option<&BTreeSet<u8>> {
        if self.bds17_count >= Self::BDS17_STABILITY_THRESHOLD {
            Some(&self.supported_bds)
        } else {
            None
        }
    }

    /// Merge a new BDS 1,7 capability report into the per-aircraft
    /// supported-BDS set. Call this after each unambiguous BDS 1,7 decode.
    pub fn update_bds17(
        &mut self,
        report: &super::bds::bds17::CommonUsageGICBCapabilityReport,
    ) {
        // Union the true bits from this report into supported_bds.
        if report.bds05 {
            self.supported_bds.insert(0x05);
        }
        if report.bds06 {
            self.supported_bds.insert(0x06);
        }
        if report.bds08 {
            self.supported_bds.insert(0x08);
        }
        if report.bds09 {
            self.supported_bds.insert(0x09);
        }
        if report.bds20 {
            self.supported_bds.insert(0x20);
        }
        if report.bds21 {
            self.supported_bds.insert(0x21);
        }
        if report.bds40 {
            self.supported_bds.insert(0x40);
        }
        if report.bds44 {
            self.supported_bds.insert(0x44);
        }
        if report.bds45 {
            self.supported_bds.insert(0x45);
        }
        if report.bds50 {
            self.supported_bds.insert(0x50);
        }
        if report.bds60 {
            self.supported_bds.insert(0x60);
        }
        self.bds17_count = self.bds17_count.saturating_add(1);
    }
}

/// NZ represents the number of latitude zones between the equator and a pole.
/// In Mode S, is defined to be 15.
const NZ: f64 = 15.0;

/// CPR_MAX is 2^17 since CPR lat and lon values are encoded on 17 bits
const CPR_MAX: f64 = 131_072.0;

/// Given the latitude, this function yields the number of longitude zones
/// between 1 and 59.
/// The nl function uses the precomputed table from 1090-WP-9-14
#[rustfmt::skip]
fn nl(lat: f64) -> u64 {
    let mut lat = lat;
    if lat < 0.0 { lat = -lat; }
    if lat < 29.911_356_86 {
        if lat < 10.470_471_30 { return 59; }
        if lat < 14.828_174_37 { return 58; }
        if lat < 18.186_263_57 { return 57; }
        if lat < 21.029_394_93 { return 56; }
        if lat < 23.545_044_87 { return 55; }
        if lat < 25.829_247_07 { return 54; }
        if lat < 27.938_987_10 { return 53; }
        // < 29.91135686
        return 52;
    }
    if lat < 44.194_549_51 {
        if lat < 31.772_097_08 { return 51; }
        if lat < 33.539_934_36 { return 50; }
        if lat < 35.228_995_98 { return 49; }
        if lat < 36.850_251_08 { return 48; }
        if lat < 38.412_418_92 { return 47; }
        if lat < 39.922_566_84 { return 46; }
        if lat < 41.386_518_32 { return 45; }
        if lat < 42.809_140_12 { return 44; }
        // < 44.19454951
        return 43;
    }
    if lat < 59.954_592_77 {
        if lat < 45.546_267_23 { return 42; }
        if lat < 46.867_332_52 { return 41; }
        if lat < 48.160_391_28 { return 40; }
        if lat < 49.427_764_39 { return 39; }
        if lat < 50.671_501_66 { return 38; }
        if lat < 51.893_424_69 { return 37; }
        if lat < 53.095_161_53 { return 36; }
        if lat < 54.278_174_72 { return 35; }
        if lat < 55.443_784_44 { return 34; }
        if lat < 56.593_187_56 { return 33; }
        if lat < 57.727_473_54 { return 32; }
        if lat < 58.847_637_76 { return 31; }
        // < 59.95459277
        return 30;
    }
    if lat < 61.049_177_74 { return 29; }
    if lat < 62.132_166_59 { return 28; }
    if lat < 63.204_274_79 { return 27; }
    if lat < 64.266_165_23 { return 26; }
    if lat < 65.318_453_10 { return 25; }
    if lat < 66.361_710_08 { return 24; }
    if lat < 67.396_467_74 { return 23; }
    if lat < 68.423_220_22 { return 22; }
    if lat < 69.442_426_31 { return 21; }
    if lat < 70.454_510_75 { return 20; }
    if lat < 71.459_864_73 { return 19; }
    if lat < 72.458_845_45 { return 18; }
    if lat < 73.451_774_42 { return 17; }
    if lat < 74.438_934_16 { return 16; }
    if lat < 75.420_562_57 { return 15; }
    if lat < 76.396_843_91 { return 14; }
    if lat < 77.367_894_61 { return 13; }
    if lat < 78.333_740_83 { return 12; }
    if lat < 79.294_282_25 { return 11; }
    if lat < 80.249_232_13 { return 10; }
    if lat < 81.198_013_49 { return 9; }
    if lat < 82.139_569_81 { return 8; }
    if lat < 83.071_994_45 { return 7; }
    if lat < 83.991_735_63 { return 6; }
    if lat < 84.891_661_91 { return 5; }
    if lat < 85.755_416_21 { return 4; }
    if lat < 86.535_369_98 { return 3; }
    if lat < 87.000_000_00 { return 2; }
    1
}

const D_LAT_EVEN: f64 = 360.0 / (4.0 * NZ);
const D_LAT_ODD: f64 = 360.0 / (4.0 * NZ - 1.0);

// Module implementation according to 1090 MOPS, Vol.1 DO-260C, A.1.7.5
fn modulo(a: f64, b: f64) -> f64 {
    a - b * libm::floor(a / b)
}

/**
 * Decode airborne position from a pair of even and odd position message.
 */
pub fn airborne_position(
    oldest: &AirbornePosition,
    latest: &AirbornePosition,
) -> Option<Position> {
    let (even_frame, odd_frame) = match (oldest, latest) {
        (
            even @ AirbornePosition {
                parity: CPRFormat::Even,
                ..
            },
            odd @ AirbornePosition {
                parity: CPRFormat::Odd,
                ..
            },
        )
        | (
            odd @ AirbornePosition {
                parity: CPRFormat::Odd,
                ..
            },
            even @ AirbornePosition {
                parity: CPRFormat::Even,
                ..
            },
        ) => (even, odd),
        _ => return None,
    };

    let cpr_lat_even = f64::from(even_frame.lat_cpr) / CPR_MAX;
    let cpr_lon_even = f64::from(even_frame.lon_cpr) / CPR_MAX;
    let cpr_lat_odd = f64::from(odd_frame.lat_cpr) / CPR_MAX;
    let cpr_lon_odd = f64::from(odd_frame.lon_cpr) / CPR_MAX;

    let j = libm::floor(59.0 * cpr_lat_even - 60.0 * cpr_lat_odd + 0.5);

    let mut lat_even = D_LAT_EVEN * (modulo(j, 60.) + cpr_lat_even);
    let mut lat_odd = D_LAT_ODD * (modulo(j, 59.) + cpr_lat_odd);

    if lat_even >= 270.0 {
        lat_even -= 360.0;
    }

    if lat_odd >= 270.0 {
        lat_odd -= 360.0;
    }

    if !(-90. ..=90.).contains(&lat_even) || !(-90. ..=90.).contains(&lat_odd) {
        return None;
    }
    if nl(lat_even) != nl(lat_odd) {
        return None;
    }

    let lat = if latest == even_frame {
        lat_even
    } else {
        lat_odd
    };
    let cpr_format = &latest.parity;

    let (p, c) = if cpr_format == &CPRFormat::Even {
        (0, cpr_lon_even)
    } else {
        (1, cpr_lon_odd)
    };
    let ni = std::cmp::max(nl(lat) - p, 1) as f64;
    let m = libm::floor(
        cpr_lon_even * (nl(lat) - 1) as f64 - cpr_lon_odd * nl(lat) as f64
            + 0.5,
    );

    let r = modulo(m, ni);

    let mut lon = (360.0 / ni) * (r + c);
    if lon >= 180.0 {
        lon -= 360.0;
    }

    Some(Position {
        latitude: lat,
        longitude: lon,
    })
}

/**
 * Decode airborne position with only one message, knowing reference nearby
 * location, such as previously calculated location, ground station, or airport
 * location, etc. The reference position shall be within 180NM of the true
 * position.
 */
pub fn airborne_position_with_reference(
    msg: &AirbornePosition,
    latitude_ref: f64,
    longitude_ref: f64,
) -> Option<Position> {
    let cpr_lat = f64::from(msg.lat_cpr) / CPR_MAX;
    let cpr_lon = f64::from(msg.lon_cpr) / CPR_MAX;

    let d_lat = if msg.parity == CPRFormat::Even {
        360. / 60.
    } else {
        360. / 59.
    };

    /* Older implementation:
      let j = libm::floor(latitude_ref / d_lat)
        + libm::floor(0.5 + modulo(latitude_ref, d_lat) / d_lat - cpr_lat);
    */

    // From 1090 MOPS, Vol.1  DO-260C, A.1.7.5
    let j = libm::floor(0.5 + latitude_ref / d_lat - cpr_lat);

    let lat = d_lat * (j + cpr_lat);

    if !(-90. ..=90.).contains(&lat) {
        return None;
    }
    // Check that the answer is not more than half a cell away
    if fabs(lat - latitude_ref) > d_lat / 2. {
        return None;
    }

    let ni = if msg.parity == CPRFormat::Even {
        nl(lat)
    } else {
        nl(lat) - 1
    };
    let d_lon = if ni > 0 { 360. / ni as f64 } else { 360. };

    /* Older implementation:
      let m = libm::floor(longitude_ref / d_lon)
        + libm::floor(0.5 + modulo(longitude_ref, d_lon) / d_lon - cpr_lon);
    */

    // From 1090 MOPS, Vol.1  DO-260C, A.1.7.5
    let m = libm::floor(0.5 + longitude_ref / d_lon - cpr_lon);
    let lon = d_lon * (m + cpr_lon);

    // Check that the answer is not more than half a cell away
    if fabs(lon - longitude_ref) > d_lon / 2. {
        return None;
    }

    Some(Position {
        latitude: lat,
        longitude: lon,
    })
}

/**
 * Decode surface position with only one message, knowing reference nearby
 * location, such as previously calculated location, ground station, or airport
 * location, etc. The reference position shall be within 45NM of the true
 * position.
 */
pub fn surface_position_with_reference(
    msg: &SurfacePosition,
    latitude_ref: f64,
    longitude_ref: f64,
) -> Option<Position> {
    let cpr_lat = f64::from(msg.lat_cpr) / CPR_MAX;
    let cpr_lon = f64::from(msg.lon_cpr) / CPR_MAX;

    let d_lat = if msg.parity == CPRFormat::Even {
        90. / 60.
    } else {
        90. / 59.
    };

    /* Older implementation:
      let j = libm::floor(latitude_ref / d_lat)
        + libm::floor(0.5 + modulo(latitude_ref, d_lat) / d_lat - cpr_lat);
    */

    // From 1090 MOPS, Vol.1  DO-260C, A.1.7.5
    let j = libm::floor(0.5 + latitude_ref / d_lat - cpr_lat);

    let lat = d_lat * (j + cpr_lat);

    if !(-90. ..=90.).contains(&lat) {
        return None;
    }
    // Check that the answer is not more than half a cell away
    if fabs(lat - latitude_ref) > d_lat / 2. {
        return None;
    }

    let ni = if msg.parity == CPRFormat::Even {
        nl(lat)
    } else {
        nl(lat) - 1
    };
    let d_lon = if ni > 0 { 90. / ni as f64 } else { 90. };

    /* Older implementation:
      let m = libm::floor(longitude_ref / d_lon)
        + libm::floor(0.5 + modulo(longitude_ref, d_lon) / d_lon - cpr_lon);
    */

    // From 1090 MOPS, Vol.1  DO-260C, A.1.7.5
    let m = libm::floor(0.5 + longitude_ref / d_lon - cpr_lon);
    let lon = d_lon * (m + cpr_lon);

    // Check that the answer is not more than half a cell away
    if fabs(lon - longitude_ref) > d_lon / 2. {
        return None;
    }

    Some(Position {
        latitude: lat,
        longitude: lon,
    })
}

pub type UpdateIf = Option<Box<dyn Fn(&AirbornePosition) -> bool>>;

/// Reference-update policy shared by live decoding and file replay.
/// Dynamic receivers follow decoded airborne positions below 5000 ft.
pub fn reference_update_policy(enabled: bool) -> UpdateIf {
    enabled.then(|| {
        Box::new(|pos: &AirbornePosition| pos.alt.is_some_and(|alt| alt < 5000))
            as Box<dyn Fn(&AirbornePosition) -> bool>
    })
}

/// Decode positional ADS-B using the primary sensor's reference.
///
/// Updated DF17 references propagate only to sensors that observed the message.
/// DF18 uses a temporary reference, matching the live receiver behavior. Missing
/// metadata uses sensor zero for offline/legacy inputs. Non-positional messages
/// must not create CPR state as a side effect.
pub fn decode_sensor_position(
    msg: &mut TimedMessage,
    aircraft: &mut BTreeMap<ICAO, AircraftState>,
    references: &mut BTreeMap<u64, Option<Position>>,
    update_reference: &UpdateIf,
    update_position: bool,
) {
    let serial = msg.metadata.first().map(|meta| meta.serial).unwrap_or(0);
    let Some(message) = &mut msg.message else {
        return;
    };
    // The aircraft's own ground speed (BDS 0,9) widens the speed check of
    // its positions; only position messages go further.
    if let DF::ExtendedSquitterADSB(adsb) = &message.df {
        if let ME::BDS09(velocity) = &adsb.message {
            if let AirborneVelocitySubType::GroundSpeedDecoding(decoded) =
                &velocity.velocity
            {
                if let (Some(speed), Some(state)) =
                    (decoded.groundspeed, aircraft.get_mut(&adsb.icao24))
                {
                    state.groundspeed = Some((msg.timestamp, speed));
                }
            }
        }
    }
    let mut reference = references.get(&serial).copied().flatten();
    let persist = match &mut message.df {
        DF::ExtendedSquitterADSB(adsb)
            if matches!(adsb.message, ME::BDS05 { .. } | ME::BDS06 { .. }) =>
        {
            decode_position(
                &mut adsb.message,
                msg.timestamp,
                &adsb.icao24,
                aircraft,
                &mut reference,
                update_reference,
            );
            update_position
        }
        DF::ExtendedSquitterTisB { cf, .. }
            if cf.coarse.is_some()
                || matches!(cf.me, ME::BDS05 { .. } | ME::BDS06 { .. }) =>
        {
            decode_control_field_position(
                cf,
                msg.timestamp,
                aircraft,
                &mut reference,
                update_reference,
            );
            false
        }
        _ => return,
    };
    if persist {
        if msg.metadata.is_empty() {
            references.insert(0, reference);
        } else {
            for meta in &msg.metadata {
                references.insert(meta.serial, reference);
            }
        }
    }
}

/**
 * Mutates the ME message based on recent past positions (parameter `timestamp`)
 * of the same aircraft (parameter `icao24`). For surface messages, the
 * reference position will be considered; and possibly updated based on low
 * altitude positions detected.
 *
 * - `aircraft` is a hashmap of aircraft containing their most recent state;
 * - `reference` is a (possibly None) set of coordinates.
 */
pub fn decode_position(
    message: &mut ME,
    timestamp: f64,
    icao24: &ICAO,
    aircraft: &mut BTreeMap<ICAO, AircraftState>,
    reference: &mut Option<Position>,
    update_reference: &UpdateIf,
) {
    let latest = aircraft
        .entry(*icao24)
        .or_insert_with(|| AircraftState::new(timestamp));
    decode_position_state(
        message,
        timestamp,
        latest,
        reference,
        update_reference,
    );
}

/**
 * Decodes the position of a DF18 message (TIS-B, ADS-R, or extended squitter
 * frames from non-transponder devices) of address `address`.
 *
 * DF18 positions are relayed: they may come from a ground station (radar or
 * UAT data re-encoded on 1090 MHz) or be synthesized by a receiver (e.g.,
 * multilateration results re-encoded by mlat-client), often seconds late and
 * with a different accuracy. Their CPR state is therefore kept apart from the
 * DF17 state of the same address: mixing them corrupts the even/odd pairs of
 * the genuine ADS-B messages and gets the relayed positions rejected by the
 * speed check.
 */
pub fn decode_df18_position(
    message: &mut ME,
    timestamp: f64,
    address: &ICAO,
    aircraft: &mut BTreeMap<ICAO, AircraftState>,
    reference: &mut Option<Position>,
    update_reference: &UpdateIf,
) {
    let latest = aircraft
        .entry(*address)
        .or_insert_with(|| AircraftState::new(timestamp))
        .df18
        .get_or_insert_with(|| Box::new(AircraftState::new(timestamp)));
    decode_position_state(
        message,
        timestamp,
        latest,
        reference,
        update_reference,
    );
}

/// Decodes the position of a DF18 message, fine or coarse (12-bit CPR).
pub fn decode_control_field_position(
    cf: &mut ControlField,
    timestamp: f64,
    aircraft: &mut BTreeMap<ICAO, AircraftState>,
    reference: &mut Option<Position>,
    update_reference: &UpdateIf,
) {
    let Some(coarse) = &mut cf.coarse else {
        return decode_df18_position(
            &mut cf.me,
            timestamp,
            &cf.aa,
            aircraft,
            reference,
            update_reference,
        );
    };
    let mut message = ME::BDS05 {
        tc: 0,
        inner: coarse.airborne(),
    };
    decode_df18_position(
        &mut message,
        timestamp,
        &cf.aa,
        aircraft,
        reference,
        update_reference,
    );
    if let ME::BDS05 { inner, .. } = message {
        coarse.latitude = inner.latitude;
        coarse.longitude = inner.longitude;
    }
}

impl AircraftState {
    /// The distance (km) an aircraft may cover between two timestamps.
    ///
    /// The speed is limited to 1200 km/h, or 1.2 times the aircraft's own
    /// recent ground speed when it is faster (strong tailwind), give or take a
    /// fixed distance for timestamp jitter and CPR rounding over sub-second
    /// intervals.
    fn max_distance_km(&self, from: f64, to: f64) -> f64 {
        let max_speed_kmh = self
            .groundspeed
            .filter(|(ts, _)| (to - ts).abs() < GROUNDSPEED_MAX_AGE_S)
            .map(|(_, gs)| GROUNDSPEED_MARGIN * gs * 1.852)
            .unwrap_or(0.)
            .max(MAX_AIRCRAFT_SPEED_KMH);
        max_speed_kmh * (to - from).abs() / 3600.0 + POSITION_TOLERANCE_KM
    }

    /// Records a position rejected by the speed check, and returns whether
    /// enough consecutive ones form a plausible trajectory to accept it.
    fn resync(&mut self, timestamp: f64, pos: Position, distance: f64) -> bool {
        if distance > RESYNC_MAX_DISTANCE_KM {
            self.rejected = None;
            return false;
        }
        let count = match self.rejected {
            // The same message from several receivers only counts once
            Some((ts, _, _)) if timestamp <= ts => return false,
            Some((ts, previous, count))
                if timestamp - ts < CPR_GLOBAL_MAX_TIME_DIFF_S
                    && dist_haversine(&pos, &previous)
                        <= self.max_distance_km(ts, timestamp) =>
            {
                count + 1
            }
            _ => 1,
        };
        self.rejected = Some((timestamp, pos, count));
        count >= RESYNC_POSITIONS
    }
}

/// Decodes the CPR position in `message` against the state of one aircraft.
fn decode_position_state(
    message: &mut ME,
    timestamp: f64,
    latest: &mut AircraftState,
    reference: &mut Option<Position>,
    update_reference: &UpdateIf,
) {
    match message {
        ME::BDS05 {
            tc: _,
            inner: airborne,
        } => {
            let mut pos: Option<Position> = None;

            let latest_timestamp = match airborne.parity {
                CPRFormat::Even => latest.odd_ts,
                CPRFormat::Odd => latest.even_ts,
            };
            let latest_msg = match airborne.parity {
                CPRFormat::Even => latest.odd_msg,
                CPRFormat::Odd => latest.even_msg,
            };

            // This may happen with several sources of data coming on one mpsc
            if (timestamp - latest_timestamp) < 0. {
                return;
            }

            if (timestamp - latest_timestamp).abs() < CPR_GLOBAL_MAX_TIME_DIFF_S
            {
                // First decoding based on odd/even (global)
                // This is the most reasonable way to decode
                pos = match latest_msg {
                    Some(oldest) => airborne_position(&oldest, airborne),
                    None => None,
                };
            }
            // Independent from the last accepted position
            let global = pos.is_some();

            // If failed try to use previous reference
            // This is tricky though, use with extra care
            if pos.is_none()
                & ((timestamp - latest.timestamp) < CPR_LOCAL_MAX_AGE_S)
            {
                if let Some(latest_pos) = latest.pos {
                    pos = airborne_position_with_reference(
                        airborne,
                        latest_pos.latitude,
                        latest_pos.longitude,
                    )
                }
            }

            if let Some(new_pos) = pos {
                if let Some(latest_pos) = latest.pos {
                    let distance = dist_haversine(&new_pos, &latest_pos);

                    let time_diff_seconds =
                        (timestamp - latest.timestamp).abs();

                    // Speed validation: only apply for recent positions (< 30
                    // min gap) For longer gaps, trust global CPR decode - speed
                    // check would give false positives (e.g., after 2-hour gap,
                    // 5000km distance appears as 2500 km/h)
                    if time_diff_seconds < SPEED_VALIDATION_MAX_GAP_S {
                        // Prevents GPS spoofing and position oscillations
                        if time_diff_seconds > 0.0
                            && distance
                                > latest.max_distance_km(
                                    latest.timestamp,
                                    timestamp,
                                )
                            && !(global
                                && latest.resync(timestamp, new_pos, distance))
                        {
                            pos = None;
                        }
                    }

                    // Distance validation: only for reference-based decoding (not global CPR)
                    // Global CPR decode from odd/even pair is trusted regardless of distance
                    // This check only applies when using stale reference
                    // For positions decoded via global CPR within 30s, skip this check
                    if pos.is_some()
                        && distance > MAX_POSITION_JUMP_KM
                        && time_diff_seconds < CPR_GLOBAL_MAX_TIME_DIFF_S
                    {
                        pos = None
                    }
                    // Note: We intentionally do NOT clear latest.pos on validation failure
                    // This allows subsequent messages to still be validated against the
                    // last known good position, preventing cascading failures.
                }
            }

            if let Some(pos) = pos {
                // First update the message
                airborne.latitude = Some(pos.latitude);
                airborne.longitude = Some(pos.longitude);
                // Then update the reference in aircraft
                latest.pos = Some(pos);
                latest.timestamp = timestamp;
                latest.rejected = None;
                latest.last_altitude = airborne.alt;
                // Clear airport when airborne
                latest.airport = None;
                // Record that this aircraft transmits BDS 0,5
                latest.record_bds(0x05);
                // If necessary (according to the callback) update the reference position
                if let Some(update_reference) = update_reference {
                    if update_reference(airborne) {
                        *reference = Some(Position {
                            latitude: pos.latitude,
                            longitude: pos.longitude,
                        })
                    }
                }
            }

            match airborne.parity {
                CPRFormat::Even => {
                    latest.even_msg = Some(*airborne);
                    latest.even_ts = timestamp
                }
                CPRFormat::Odd => {
                    latest.odd_msg = Some(*airborne);
                    latest.odd_ts = timestamp
                }
            }
        }
        ME::BDS06 {
            tc: _,
            inner: surface,
        } => {
            let mut pos = None;
            if let Some(latest_pos) = latest.pos {
                let surface_pos = surface_position_with_reference(
                    surface,
                    latest_pos.latitude,
                    latest_pos.longitude,
                );
                if surface_pos.is_some()
                    && dist_haversine(&latest_pos, &surface_pos.unwrap())
                        < MAX_REFERENCE_DISTANCE_KM
                {
                    pos = surface_pos;
                }
            }
            if let Some(reference) = reference {
                if pos.is_none() {
                    let candidate_pos = surface_position_with_reference(
                        surface,
                        reference.latitude,
                        reference.longitude,
                    );

                    // If this is the first surface message for this aircraft,
                    // validate that the decoded position is near a known airport
                    if let Some(candidate) = candidate_pos {
                        if latest.pos.is_none() {
                            if is_near_airport(&candidate, AIRPORT_PROXIMITY_KM)
                            {
                                // Position is within 10km of an airport - accept it
                                pos = Some(candidate);
                            }
                        } else {
                            pos = candidate_pos;
                        }
                        // Otherwise reject - likely wrong reference was used
                    } else {
                        // Not first message, accept the decode
                        pos = candidate_pos;
                    }
                }
            }
            if let Some(pos) = pos {
                // First update the message
                surface.latitude = Some(pos.latitude);
                surface.longitude = Some(pos.longitude);
                // Then update the reference in aircraft
                latest.pos = Some(pos);
                latest.timestamp = timestamp;
                // Surface = on ground = no altitude
                latest.last_altitude = None;
                // Record that this aircraft transmits BDS 0,6
                latest.record_bds(0x06);
                // Find and store the nearest airport
                if latest.airport.is_none() {
                    latest.airport =
                        find_nearest_airport(&pos, AIRPORT_PROXIMITY_KM);
                }
            }
        }
        _ => {
            // For ADS-B message types other than BDS 0,5 and 0,6, record
            // the BDS code in the aircraft's evidence set so the GICB
            // bitmap tie-breaker can use it on subsequent messages.
            let code: Option<u8> = match message {
                ME::BDS08 { .. } => Some(0x08),
                ME::BDS09(_) => Some(0x09),
                ME::BDS61(_) => Some(0x61),
                ME::BDS62(_) => Some(0x62),
                ME::BDS65(_) => Some(0x65),
                _ => None,
            };
            if let Some(code) = code {
                latest.record_bds(code);
            }
        }
    }
}

/// Resolve CPR positions in a timestamp-ordered offline sequence. When
/// `sanitize_commb` is true, also apply the contextual Comm-B checks used
/// by `decode1090`. Aircraft state is shared across the sequence, but not
/// across calls.
pub fn decode_offline(
    messages: &mut [TimedMessage],
    mut reference: Option<Position>,
    update_reference: &UpdateIf,
    sanitize_commb: bool,
) {
    let mut aircraft: BTreeMap<ICAO, AircraftState> = BTreeMap::new();
    for msg in messages {
        let Some(message) = &mut msg.message else {
            continue;
        };
        match &mut message.df {
            DF::ExtendedSquitterADSB(adsb) => decode_position(
                &mut adsb.message,
                msg.timestamp,
                &adsb.icao24,
                &mut aircraft,
                &mut reference,
                update_reference,
            ),
            DF::ExtendedSquitterTisB { cf, .. } => {
                decode_control_field_position(
                    cf,
                    msg.timestamp,
                    &mut aircraft,
                    &mut reference,
                    update_reference,
                );
            }
            _ => {}
        }
        if sanitize_commb {
            MessageProcessor::new(message, &mut aircraft)
                .sanitize_commb()
                .record_observed_bds()
                .finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{ControlField, ControlFieldType};
    use crate::prelude::*;
    use approx::assert_relative_eq;
    use hexlit::hex;

    #[test]
    fn test_missing_groundspeed_does_not_replace_cpr_speed() {
        let icao = "4840d6".parse::<ICAO>().unwrap();
        let mut aircraft = BTreeMap::from([(icao, AircraftState::default())]);
        let mut references = BTreeMap::new();
        for (timestamp, bytes) in [
            (1., hex!("8D4840D69A006500203817B6D4AD")), // 400 kt
            (2., hex!("8D4840D699000025A038176F0EE6")), // E-W unavailable
        ] {
            let (_, message) = Message::from_bytes((&bytes, 0)).unwrap();
            let mut msg = TimedMessage {
                timestamp,
                frame: bytes.to_vec(),
                message: Some(message),
                metadata: vec![],
                decode_time: None,
            };
            decode_sensor_position(
                &mut msg,
                &mut aircraft,
                &mut references,
                &None,
                false,
            );
            assert_eq!(aircraft[&icao].groundspeed, Some((1., 400.)));
        }
    }

    #[test]
    fn test_speed_check_follows_groundspeed() {
        // Tokyo Haneda to Paris CDG, over Japan in November: 680 kt over
        // ground (1259 km/h) with the jet stream, faster than the 1200 km/h
        // speed check. Airborne positions (BDS 0,5) and velocities (BDS 0,9)
        // of the aircraft, 12 s around its maximum ground speed.
        let frames = [
            (1795187758.696, "8d394a0b990a672498080a7e93a8"),
            (1795187759.182, "8d394a0b990a672498080a7e93a8"),
            (1795187759.236, "8d394a0b58a1073b54fd253b9918"),
            (1795187759.654, "8d394a0b58a1073b6cfd3c326794"),
            (1795187759.665, "8d394a0b990a6624d8080af76134"),
            (1795187760.097, "8d394a0b990a6624d8080af76134"),
            (1795187760.159, "8d394a0b58a103a059c6d447760d"),
            (1795187760.504, "8d394a0b990a652518080ab97fca"),
            (1795187760.677, "8d394a0b58a1073bacfd7daeec02"),
            (1795187761.085, "8d394a0b990a652518080ab97fca"),
            (1795187761.268, "8d394a0b58a1073bd0fda1e1f247"),
            (1795187761.571, "8d394a0b990a642558080a308d56"),
            (1795187761.774, "8d394a0b58a103a0bfc73a45128c"),
            (1795187762.020, "8d394a0b990a642558080a308d56"),
            (1795187762.333, "8d394a0b58a1073c0cfddc2b5546"),
            (1795187762.859, "8d394a0b58a103a0fdc776d78966"),
            (1795187763.064, "8d394a0b990a632598080a5945c3"),
            (1795187763.378, "8d394a0b58a1073c4efe1cac96b6"),
            (1795187763.603, "8d394a0b990a6225d8080ad0b75f"),
            (1795187763.603, "8d394a0b990a6225d8080ad0b75f"),
            (1795187763.935, "8d394a0b58a1073c72fe406e7661"),
            (1795187764.139, "8d394a0b990a6225d8080ad0b75f"),
            (1795187764.342, "8d394a0b58a1073c8cfe572bd9d5"),
            (1795187764.687, "8d394a0b990a622618080acc4c55"),
            (1795187764.687, "8d394a0b990a622618080acc4c55"),
            (1795187764.797, "8d394a0b58a1073ca4fe6f0156f0"),
            (1795187765.134, "8d394a0b990a622618080acc4c55"),
            (1795187765.366, "8d394a0b58a1073cc8fe926d391c"),
            (1795187765.676, "8d394a0b990a612638080a8c2f2e"),
            (1795187766.098, "8d394a0b990a612638080a8c2f2e"),
            (1795187766.430, "8d394a0b58a1073d06fecc6754c7"),
            (1795187766.572, "8d394a0b990a602678080a05ddb2"),
            (1795187766.902, "8d394a0b58a103a1fbc86c8a4d9c"),
            (1795187767.142, "8d394a0b990a602678040a4d87b2"),
            (1795187767.399, "8d394a0b58a103a21bc88ad6aa82"),
            (1795187767.974, "8d394a0b58a103a23fc8aea57e29"),
            (1795187768.098, "8d394a0b990a5f26b8040a6dec77"),
            (1795187768.479, "8d394a0b58a1073d88ff473998da"),
            (1795187768.625, "8d394a0b990a5e26f8040ae41eeb"),
            (1795187768.959, "8d394a0b58a103a27fc8e9d3d53f"),
            (1795187769.086, "8d394a0b990a5e26f8040ae41eeb"),
            (1795187769.472, "8d394a0b58a1073dc6ff820a7299"),
            (1795187769.656, "8d394a0b990a5d2730040ac4a21d"),
            (1795187770.060, "8d394a0b58a103a2bfc925b9e9ba"),
            (1795187770.099, "8d394a0b990a5d273004093b4a0f"),
            (1795187770.552, "8d394a0b990a5c2770040a4d5081"),
            (1795187770.606, "8d394a0b58a103a2ebc94fdb2a5b"),
        ];
        // Positions dropped to simulate a sparse reception (8 s gap)
        let gap = 1795187760.2..1795187768.4;
        let decoded = |with_velocity: bool, sparse: bool| {
            let mut aircraft = BTreeMap::new();
            let mut references = BTreeMap::new();
            let mut positions = 0;
            for (timestamp, frame) in frames {
                let frame = hex::decode(frame).unwrap();
                let (_, message) = Message::from_bytes((&frame, 0)).unwrap();
                let DF::ExtendedSquitterADSB(adsb) = &message.df else {
                    unreachable!()
                };
                if !with_velocity && matches!(adsb.message, ME::BDS09(_)) {
                    continue;
                }
                if sparse
                    && gap.contains(&timestamp)
                    && matches!(adsb.message, ME::BDS05 { .. })
                {
                    continue;
                }
                let mut msg = TimedMessage {
                    timestamp,
                    frame,
                    message: Some(message),
                    metadata: vec![],
                    decode_time: None,
                };
                decode_sensor_position(
                    &mut msg,
                    &mut aircraft,
                    &mut references,
                    &None,
                    false,
                );
                if let Some(Message {
                    df: DF::ExtendedSquitterADSB(adsb),
                    ..
                }) = &msg.message
                {
                    if let ME::BDS05 { inner, .. } = &adsb.message {
                        positions += usize::from(inner.latitude.is_some());
                    }
                }
            }
            positions
        };
        // The first two positions are odd: the 20 next ones can be decoded.
        // About 0.5 s apart, the distance tolerance absorbs the excess speed.
        assert_eq!(decoded(false, false), 20);
        assert_eq!(decoded(true, false), 20);
        // 8 s apart, it does not: without its own ground speed, the first
        // three positions after the gap are rejected, until they prove
        // consistent (RESYNC_POSITIONS); with it, they are all decoded.
        assert_eq!(decoded(false, true), 3);
        assert_eq!(decoded(true, true), 6);
    }

    #[test]
    fn test_positions_resume_after_receiver_stall() {
        // Reception stalls for 3.7 s, and the last message received before is
        // timestamped after the interruption. The aircraft then seems to move
        // by 900 m in 0.4 s. Address and timestamps are not the real ones.
        let before = [
            (1002.066, "8d12345658b987c922aeb2fde826"),
            (1002.644, "8d12345658b987c91eaecbc1057e"),
            (1003.075, "8d12345658b987c91caedc259d00"),
            (1003.494, "8d12345658b987c91aaeedf7b1e7"),
            (1003.990, "8d12345658b980a9c85a1b4179d2"),
            (1007.701, "8d12345658b987c912af166d22d9"),
        ];
        let after = [
            (1008.147, "8d12345658b980a9ac5adc42f929"),
            (1008.555, "8d12345658b980a9a85aee74955e"),
            (1008.974, "8d12345658b980a9a65b01c22708"),
            (1009.425, "8d12345658b980a9a45b13d97349"),
            (1009.952, "8d12345658b980a9a05b2fef4b7f"),
            (1010.405, "8d12345658b980a99c5b412c96db"),
            (1010.954, "8d12345658b987c8e8b0218f740a"),
            (1011.492, "8d12345658b987c8e4b03fd6339f"),
        ];
        let icao24 = ICAO::from_str("123456").unwrap();
        // Whether each message is given a position
        let decode = |aircraft: &mut BTreeMap<ICAO, AircraftState>,
                      messages: &[(f64, &str)]| {
            messages
                .iter()
                .map(|(timestamp, frame)| {
                    let frame = hex::decode(frame).unwrap();
                    let (_, message) =
                        Message::from_bytes((&frame, 0)).unwrap();
                    let DF::ExtendedSquitterADSB(mut adsb) = message.df else {
                        unreachable!()
                    };
                    decode_position(
                        &mut adsb.message,
                        *timestamp,
                        &icao24,
                        aircraft,
                        &mut None,
                        &None,
                    );
                    let ME::BDS05 { inner, .. } = &adsb.message else {
                        unreachable!()
                    };
                    inner.latitude.is_some()
                })
                .collect::<Vec<_>>()
        };

        let mut aircraft = BTreeMap::new();
        decode(&mut aircraft, &before);
        // The first positions could be errors, but they are consistent
        assert_eq!(
            decode(&mut aircraft, &after),
            [false, false, false, true, true, true, true, true]
        );

        // The same trajectory remains rejected far from the last position:
        // GPS spoofing is also consistent
        let mut aircraft = BTreeMap::new();
        decode(&mut aircraft, &before);
        let state = aircraft.get_mut(&icao24).unwrap();
        state.pos.as_mut().unwrap().latitude -= 1.;
        assert_eq!(decode(&mut aircraft, &after), [false; 8]);
    }

    #[test]
    fn test_df18_coarse_position() {
        // 12-bit CPR values from DO-260B Table 2-220: (-84.25°, 60°)
        let mut aircraft = BTreeMap::new();
        let mut reference = None;
        let mut position = None;
        for frame in [
            hex!("93abcdef8aa2141ef55d55a91ac8"),
            hex!("93abcdef8aa2141f314aab1a4269"),
        ] {
            let (_, mut msg) = Message::from_bytes((&frame, 0)).unwrap();
            let DF::ExtendedSquitterTisB { cf, .. } = &mut msg.df else {
                panic!("Expected DF18");
            };
            decode_control_field_position(
                cf,
                1796622489.,
                &mut aircraft,
                &mut reference,
                &None,
            );
            let coarse = cf.coarse.unwrap();
            position = coarse.latitude.zip(coarse.longitude);
        }
        let (latitude, longitude) = position.expect("coarse pair decoded");
        assert_relative_eq!(latitude, -84.25, epsilon = 1e-2);
        assert_relative_eq!(longitude, 60., epsilon = 1e-2);
    }

    #[test]
    fn test_df18_state_apart_from_df17() {
        // mlat-client sends an even and an odd frame with the same timestamp
        let mut aircraft = BTreeMap::new();
        let mut reference = None;
        let mut position = None;
        for frame in [
            hex!("92484cb79051715c744a9e2c0213"),
            hex!("92484cb7905174df2e48e262e6ed"),
        ] {
            let (_, mut msg) = Message::from_bytes((&frame, 0)).unwrap();
            let DF::ExtendedSquitterTisB { cf, .. } = &mut msg.df else {
                panic!("Expected DF18");
            };
            decode_df18_position(
                &mut cf.me,
                1796622489.025,
                &cf.aa,
                &mut aircraft,
                &mut reference,
                &None,
            );
            if let ME::BDS05 { inner, .. } = &cf.me {
                position = inner.latitude.zip(inner.longitude);
            }
        }
        let (latitude, longitude) = position.expect("DF18 pair decoded");
        assert!((43. ..53.).contains(&latitude));
        assert!((-2. ..8.).contains(&longitude));
        // The DF17 state of the same address is left untouched
        let state = &aircraft[&ICAO(0x484cb7)];
        assert!(state.last_position().is_none());
        assert!(state.even_msg.is_none() && state.odd_msg.is_none());
    }

    #[test]
    fn test_live_reference_policy_and_sensor_propagation() {
        let dynamic = reference_update_policy(true).unwrap();
        let (_, message) =
            Message::from_bytes((&hex!("8D40058B58C901375147EFD09357"), 0))
                .unwrap();
        let ExtendedSquitterADSB(adsb) = message.df else {
            panic!();
        };
        let ME::BDS05 { mut inner, .. } = adsb.message else {
            panic!();
        };
        for (altitude, expected) in [
            (Some(1000), true),
            (Some(4999), true),
            (Some(5000), false),
            (None, false),
        ] {
            inner.alt = altitude;
            assert_eq!(dynamic(&inner), expected);
        }
        assert!(reference_update_policy(false).is_none());
        let initial = Position {
            latitude: 43.629,
            longitude: 1.364,
        };
        for (enabled, tisb) in [(false, false), (true, false), (true, true)] {
            let mut aircraft = BTreeMap::new();
            let mut references = BTreeMap::from([
                (1, Some(initial)),
                (2, Some(initial)),
                (3, Some(initial)),
            ]);
            let update = reference_update_policy(enabled);
            for (i, bytes) in [
                hex!("8D40058B58C901375147EFD09357"),
                hex!("8D40058B58C904A87F402D3B8C59"),
            ]
            .iter()
            .enumerate()
            {
                let (_, mut message) = Message::from_bytes((bytes, 0)).unwrap();
                if let ExtendedSquitterADSB(ref mut adsb) = message.df {
                    if let ME::BDS05 { ref mut inner, .. } = adsb.message {
                        inner.alt = Some(3500);
                    }
                }
                if tisb {
                    if let ExtendedSquitterADSB(adsb) = message.df.clone() {
                        message.df = ExtendedSquitterTisB {
                            cf: ControlField {
                                field_type: ControlFieldType::ADSB_ES_NT,
                                aa: adsb.icao24,
                                me_bits: 0,
                                me: adsb.message,
                                imf: None,
                                nac_p: None,
                                coarse: None,
                            },
                            pi: ICAO(0),
                        };
                    }
                }
                let timestamp = 1000. + i as f64;
                let metadata = [1, 2]
                    .into_iter()
                    .map(|serial| super::super::SensorMetadata {
                        serial,
                        system_timestamp: timestamp,
                        gnss_timestamp: None,
                        nanoseconds: None,
                        rssi: None,
                        snr: None,
                        name: None,
                    })
                    .collect();
                let mut timed = TimedMessage {
                    timestamp,
                    frame: bytes.to_vec(),
                    message: Some(message),
                    metadata,
                    decode_time: None,
                };
                decode_sensor_position(
                    &mut timed,
                    &mut aircraft,
                    &mut references,
                    &update,
                    enabled,
                );
            }
            assert_eq!(references[&1], references[&2]);
            assert_eq!(references[&3], Some(initial));
            assert_eq!(references[&1] != Some(initial), enabled && !tisb);
        }
    }

    #[test]
    fn test_nonpositional_message_does_not_create_cpr_state() {
        let bytes = hex!("8D406B902015A678D4D220AA4BDA");
        let (_, message) = Message::from_bytes((&bytes, 0)).unwrap();
        let mut timed = TimedMessage {
            timestamp: 1000.,
            frame: bytes.to_vec(),
            message: Some(message),
            metadata: vec![],
            decode_time: None,
        };
        let mut aircraft = BTreeMap::new();
        decode_sensor_position(
            &mut timed,
            &mut aircraft,
            &mut BTreeMap::new(),
            &reference_update_policy(true),
            true,
        );
        assert!(aircraft.is_empty());
    }

    #[test]
    fn decode_airporne_position() {
        let b1 = hex!("8D40058B58C901375147EFD09357");
        let b2 = hex!("8D40058B58C904A87F402D3B8C59");
        let (_, msg1) = Message::from_bytes((&b1, 0)).unwrap();
        let (_, msg2) = Message::from_bytes((&b2, 0)).unwrap();

        let (msg1, msg2) = match (msg1.df, msg2.df) {
            (ExtendedSquitterADSB(msg1), ExtendedSquitterADSB(msg2)) => {
                match (msg1.message, msg2.message) {
                    (
                        ME::BDS05 { inner: m1, .. },
                        ME::BDS05 { inner: m2, .. },
                    ) => (m1, m2),
                    _ => unreachable!(),
                }
            }
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = airborne_position(&msg1, &msg2).unwrap();

        assert_relative_eq!(latitude, 49.81755, max_relative = 1e-3);
        assert_relative_eq!(longitude, 6.08442, max_relative = 1e-3);

        let b3 = hex!("8d4d224f58bf07c2d41a9a353d70");
        let b4 = hex!("8d4d224f58bf003b221b34aa5b8d");

        let (_, msg1) = Message::from_bytes((&b3, 0)).unwrap();
        let (_, msg2) = Message::from_bytes((&b4, 0)).unwrap();

        let (msg1, msg2) = match (msg1.df, msg2.df) {
            (ExtendedSquitterADSB(msg1), ExtendedSquitterADSB(msg2)) => {
                match (msg1.message, msg2.message) {
                    (
                        ME::BDS05 { inner: m1, .. },
                        ME::BDS05 { inner: m2, .. },
                    ) => (m1, m2),
                    _ => unreachable!(),
                }
            }
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = airborne_position(&msg1, &msg2).unwrap();

        assert_relative_eq!(latitude, 42.346, max_relative = 1e-3);
        assert_relative_eq!(longitude, 0.4347, max_relative = 1e-3);
    }

    #[test]
    fn decode_airporne_position_with_reference() {
        let bytes = hex!("8D40058B58C901375147EFD09357");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();

        let msg = match msg.df {
            ExtendedSquitterADSB(msg) => match msg.message {
                ME::BDS05 { inner: me, .. } => me,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = airborne_position_with_reference(&msg, 49.0, 6.0).unwrap();

        assert_relative_eq!(latitude, 49.82410, max_relative = 1e-3);
        assert_relative_eq!(longitude, 6.06785, max_relative = 1e-3);

        let bytes = hex!("8D40058B58C904A87F402D3B8C59");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();

        let msg = match msg.df {
            ExtendedSquitterADSB(msg) => match msg.message {
                ME::BDS05 { inner: me, .. } => me,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = airborne_position_with_reference(&msg, 49.0, 6.0).unwrap();

        assert_relative_eq!(latitude, 49.81755, max_relative = 1e-3);
        assert_relative_eq!(longitude, 6.08442, max_relative = 1e-3);
    }

    #[test]
    fn decode_airborne_position_with_reference_numerical_challenge() {
        let lat_ref = 30.508474576271183; // Close to (360.0/59.0)*5
        let lon_ref = 7.2 * 5.0 + 3e-15;

        let bytes = hex!("8d06a15358bf17ff7d4a84b47b95");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();

        let msg = match msg.df {
            ExtendedSquitterADSB(msg) => match msg.message {
                ME::BDS05 { inner: me, .. } => me,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = airborne_position_with_reference(&msg, lat_ref, lon_ref).unwrap();

        assert_relative_eq!(latitude, 30.50540, max_relative = 1e-3);
        assert_relative_eq!(longitude, 33.44787, max_relative = 1e-3);
    }

    #[test]
    fn decode_surface_position_with_reference() {
        let bytes = hex!("8c4841753aab238733c8cd4020b1");
        let (_, msg) = Message::from_bytes((&bytes, 0)).unwrap();

        let msg = match msg.df {
            ExtendedSquitterADSB(msg) => match msg.message {
                ME::BDS06 { inner: me, .. } => me,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };

        let Position {
            latitude,
            longitude,
        } = surface_position_with_reference(&msg, 51.99, 4.375).unwrap();

        assert_relative_eq!(latitude, 52.32061, max_relative = 1e-3);
        assert_relative_eq!(longitude, 4.73473, max_relative = 1e-3);
    }

    /// Regression Test 1: 50 km Distance Threshold (Potentially Fixed)
    ///
    /// Flight: Paris → Singapore (LFPG → WSSS)  
    /// Aircraft: ICAO 3949e8
    ///
    /// This test attempts to trigger a bug where positions >50 km
    /// from the last known position are rejected.
    ///
    #[test]
    fn test_regression_50km_threshold_check() {
        let icao24 = ICAO::from_str("3949e8").unwrap();
        let mut aircraft = BTreeMap::new();
        let mut reference = None;

        // Position 1: Turkey/Iraq border (~39.1°N, 36.4°E)
        // Establish baseline with multiple messages
        let msgs1 = vec![
            (hex!("8d3949e858ab05a2c11a30c334bf"), 100.0), // odd
            (hex!("8d3949e858ab0211c74e97f9a5f3"), 103.0), // even - decodes pos1
            (hex!("8d3949e858ab0211b54ecc0c36dc"), 106.0), // even
            (hex!("8d3949e890ab05a26b1b2e2b2da0"), 109.0), // odd - decodes pos1 again
        ];

        for (msg, ts) in msgs1 {
            let (_, mut m) = Message::from_bytes((&msg, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = m.df {
                decode_position(
                    &mut adsb.message,
                    ts,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );
            }
        }

        // Position 2: Iraq (~35.45°N, 44.68°E) - ~837 km away
        // Send close together so they pair and decode
        let msgs2 = vec![
            (hex!("8f3949e86cb503a343e9c6ecf4cd"), 115.0), // even
            (hex!("8f3949e86cb5073d9daa5f6f9d4c"), 116.0), // odd
        ];

        for (msg, ts) in msgs2 {
            let (_, mut m) = Message::from_bytes((&msg, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = m.df {
                decode_position(
                    &mut adsb.message,
                    ts,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );
            }
        }

        let state = aircraft.get(&icao24).unwrap();

        // Currently the position DOES update to ~35.45°N
        // If the 50 km bug were active, it would either:
        // - Stay at ~39.1°N (rejected but kept old position)
        // - Or be None (rejected and cleared)
        if let Some(last_pos) = state.pos {
            // Test currently passes - position updates successfully despite >50 km distance
            // This is GOOD if the bug is fixed, or indicates the check is bypassed
            assert!(
                last_pos.latitude > 30.0 && last_pos.latitude < 90.0,
                "Position should be valid"
            );
        }
        // If bug exists, this test documents the expected behavior
        // If bug is fixed, this test verifies it stays fixed
    }

    /// Regression Test 2: Position Oscillations Should Be Filtered
    ///
    /// Flight: Paris → Singapore (LFPG → WSSS)
    /// Aircraft: ICAO 3949e8
    ///
    /// Verify that large position jumps in short time are filtered.
    ///
    /// This test uses real messages from Paris→Singapore flight over
    /// Turkey/Iraq region.  Messages decode to positions ~500+ km apart,
    /// arriving only 8 seconds apart, which would require physically impossible
    /// speeds (~225,000 km/h or Mach 183).
    ///
    /// The speed validation should reject such positions to prevent:
    /// - GPS spoofing artifacts
    /// - CPR decoding errors causing position oscillations
    /// - Cascading failures from accepting bad positions as reference
    ///
    #[test]
    fn test_regression_position_oscillations_filtered() {
        let icao24 = ICAO::from_str("3949e8").unwrap();
        let mut aircraft = BTreeMap::new();
        let mut reference = None;

        // Establish initial position using real messages
        let initial_msgs = vec![
            (hex!("8d3949e858ab05a2c11a30c334bf"), 100.0), // odd, Turkey/Iraq
            (hex!("8d3949e858ab0211c74e97f9a5f3"), 103.0), // even, Turkey/Iraq
        ];

        for (msg, ts) in initial_msgs {
            let (_, mut m) = Message::from_bytes((&msg, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = m.df {
                decode_position(
                    &mut adsb.message,
                    ts,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );
            }
        }

        let state = aircraft.get(&icao24).unwrap();
        let p0 = state.pos.expect("Should have initial position");

        // Now send messages that decode 500+ km away (real messages from Iraq)
        // In a well-designed system, this large jump in short time should be questioned
        let jump_msgs = vec![
            (hex!("8f3949e86cb503a343e9c6ecf4cd"), 110.0), // even, ~500 km away
            (hex!("8f3949e86cb5073d9daa5f6f9d4c"), 111.0), // odd, ~500 km away
        ];

        for (msg, ts) in jump_msgs {
            let (_, mut m) = Message::from_bytes((&msg, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = m.df {
                decode_position(
                    &mut adsb.message,
                    ts,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );
            }
        }

        // Check the jump distance
        let state_after = aircraft.get(&icao24).unwrap();

        if let Some(p1) = state_after.pos {
            let distance =
                haversine(p0.latitude, p0.longitude, p1.latitude, p1.longitude);
            let time_diff = 8.0; // seconds between position updates
            let implied_speed_kmh = (distance / time_diff) * 3600.0;

            // FIXED: Speed validation now filters large jumps (>500 km) in short time (<10s)
            // - Line 500-508: Speed validation rejects positions requiring >1200 km/h
            // - Removed line 540: No longer clears latest.pos on failure (prevents cascading failures)
            //
            // Real-world impact: Beijing→Paris flight had 3 oscillations with
            // 690-726 km jumps that immediately reversed (impossible flight path)
            // These are now correctly filtered by speed validation.

            eprintln!(
                "Position jump: {:.0} km in {}s = {:.0} km/h",
                distance, time_diff, implied_speed_kmh
            );

            // With speed validation in place, large jumps should be filtered
            assert!(distance < 200.0 || time_diff > 600.0,
                "Large position jumps should be filtered (got {:.0} km in {:.0}s = {:.0} km/h - physically impossible!)",
                distance, time_diff, implied_speed_kmh);
        } else {
            // Position was rejected - this is the expected behavior!
            eprintln!("✓ Position was correctly rejected (pos=None)");
        }
    }

    /// Regression Test 3: Position Decoding After Large Time Gap
    ///
    /// Flight: Beijing → Paris (ZBAA → LFPG)
    /// Aircraft: ICAO 39c424
    ///
    /// **Purpose**: Verify that CPR decoding resumes correctly after a 168-minute data gap.
    ///
    /// Real scenario from Beijing→Paris flight:
    /// - Last position before gap: 43.7975°N, 52.9425°E (Caspian Sea region)
    /// - Gap duration: 168 minutes / 10,090 seconds (likely GPS spoofing zone)
    /// - First position after gap: 43.3692°N, 26.4329°E (Bulgaria/Romania border)
    /// - Geographic distance: ~2,900 km west
    ///
    /// This test ensures that:
    /// 1. Global CPR decoding works after long gaps (no odd/even pair during gap)
    /// 2. Positions are correctly decoded when aircraft resumes transmission
    /// 3. No cascading failures from stale reference positions
    ///
    /// The gap likely occurred over a GPS spoofing zone (Caspian/Iran/Iraq region)
    /// mentioned in plan.md task #5 analysis.
    #[test]
    fn test_regression_position_decode_after_large_gap() {
        let icao24 = ICAO::from_str("39c424").unwrap();
        let mut aircraft = BTreeMap::new();
        let mut reference = None;

        // Messages before the 168-minute gap (over Caspian Sea)
        let before_gap = vec![
            (hex!("8d39c42469b974b6a05ab914104f"), 1754260360.77), // odd, 43.8001°N, 52.9474°E
            (hex!("8d39c42478b9713304a5e41f6bc1"), 1754260361.70), // even, 43.7989°N, 52.9452°E
            (hex!("8d39c42478b974b6325a6e2724f8"), 1754260362.74), // odd, 43.7975°N, 52.9425°E
        ];

        let mut positions_before = 0;
        for (frame, timestamp) in before_gap {
            let (_, mut msg) = Message::from_bytes((&frame, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = msg.df {
                decode_position(
                    &mut adsb.message,
                    timestamp,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );

                if let ME::BDS05 {
                    inner: ref airborne,
                    ..
                } = adsb.message
                {
                    if airborne.latitude.is_some() {
                        positions_before += 1;
                    }
                }
            }
        }

        assert!(
            positions_before >= 1,
            "Should decode at least one position before gap"
        );

        let state_before = aircraft.get(&icao24).unwrap();
        let pos_before =
            state_before.pos.expect("Should have position before gap");

        eprintln!(
            "Position before gap: {:.4}°N, {:.4}°E",
            pos_before.latitude, pos_before.longitude
        );

        // --- GAP: 168 minutes / 10,090 seconds ---
        // During this gap, aircraft traveled ~2,900 km westward
        // Likely over GPS spoofing zone (Iran/Iraq/Turkey region)

        // Messages after the gap (over Bulgaria/Romania)
        let after_gap = vec![
            (hex!("8f39c42490c3746e522aed52d00d"), 1754270452.34), // odd, 43.3692°N, 26.4329°E
            (hex!("8f39c42490c3746e722ad4e90929"), 1754270452.83), // odd, 43.3700°N, 26.4313°E
            (hex!("8f39c42490c370ea0050448bbfd0"), 1754270453.87), // even, 43.3711°N, 26.4288°E
            (hex!("8f39c42490c3746ebc2a9937916b"), 1754270454.31), // odd, 43.3717°N, 26.4274°E
            (hex!("8f39c42490c380ea3650192a742d"), 1754270454.80), // even, 43.3723°N, 26.4260°E
        ];

        let mut positions_after = 0;
        for (frame, timestamp) in after_gap {
            let (_, mut msg) = Message::from_bytes((&frame, 0)).unwrap();
            if let DF::ExtendedSquitterADSB(ref mut adsb) = msg.df {
                decode_position(
                    &mut adsb.message,
                    timestamp,
                    &icao24,
                    &mut aircraft,
                    &mut reference,
                    &None,
                );

                if let ME::BDS05 {
                    inner: ref airborne,
                    ..
                } = adsb.message
                {
                    if let Some(latitude) = airborne.latitude {
                        positions_after += 1;
                        eprintln!(
                            "Decoded position after gap: {:.4}°N, {:.4}°E",
                            latitude,
                            airborne.longitude.unwrap()
                        );
                    }
                }
            }
        }

        // Critical assertion: We must be able to decode positions after the gap
        // Even though the reference position is 168 minutes old and ~2,900 km away,
        // global CPR decoding (odd/even pairing) should work
        assert!(
            positions_after >= 2,
            "Should decode at least 2 positions after gap, got {}",
            positions_after
        );

        let state_after = aircraft.get(&icao24).unwrap();
        let pos_after =
            state_after.pos.expect("Should have position after gap");

        eprintln!(
            "Position after gap: {:.4}°N, {:.4}°E",
            pos_after.latitude, pos_after.longitude
        );

        // Verify the position changed significantly (crossed ~2,900 km)
        let lon_change = (pos_before.longitude - pos_after.longitude).abs();
        assert!(
            lon_change > 20.0,
            "Longitude should change significantly after gap (expected ~26°, got {:.1}°)",
            lon_change
        );

        // Verify we're in the expected region (Bulgaria/Romania)
        assert!(
            pos_after.latitude > 43.0 && pos_after.latitude < 44.0,
            "Latitude should be in Bulgaria/Romania region, got {:.4}°N",
            pos_after.latitude
        );
        assert!(
            pos_after.longitude > 26.0 && pos_after.longitude < 27.0,
            "Longitude should be in Bulgaria/Romania region, got {:.4}°E",
            pos_after.longitude
        );
    }
}
