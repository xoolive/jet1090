//! Columns of the Parquet files written by jet1090 and decode1090.
//!
//! Both applications share the same schema, so that live recordings and
//! converted captures can be queried together.
use std::sync::Arc;

use ::parquet::basic::{Compression, Encoding, ZstdLevel};
use ::parquet::file::metadata::KeyValue;
use ::parquet::file::properties::WriterProperties;
use ::parquet::schema::types::ColumnPath;
use arrow_array::{
    ArrayRef, BinaryArray, Decimal128Array, Float32Array, Float64Array,
    Int16Array, Int32Array, Int64Array, Int8Array, ListArray, RecordBatch,
    StringArray, StructArray, TimestampMicrosecondArray,
};
use arrow_buffer::OffsetBuffer;
use arrow_schema::{ArrowError, DataType, Field, Fields, Schema, TimeUnit};

use crate::decode::bds::bds09::AirborneVelocitySubType::{
    AirspeedSubsonic, AirspeedSupersonic, GroundSpeedDecoding,
};
use crate::decode::bds::bds09::AirspeedType::{IAS, TAS};
use crate::decode::bds::bds65::{ADSBVersionAirborne, ADSBVersionSurface};
use crate::decode::SensorMetadata;
use crate::prelude::*;

/// Small row groups let readers skip data based on timestamps
const ROW_GROUP_ROWS: usize = 122_880;

/// Stored in each file: increment when columns are renamed, removed or change
/// type or meaning
pub const SCHEMA_VERSION: u32 = 1;

/// The columns common to most messages. All other fields can be decoded again
/// from the raw frame.
#[derive(Debug, Default)]
pub struct Row {
    /// Unix timestamp, in microseconds
    pub timestamp: i64,
    frame: Vec<u8>,
    icao24: Option<String>,
    df: Option<i8>,
    /// Control field of DF18 messages, as in the JSON output
    tisb: Option<String>,
    /// Comma-separated if several Comm-B registers are plausible
    bds: Option<String>,
    callsign: Option<String>,
    squawk: Option<String>,
    altitude: Option<i32>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    groundspeed: Option<f64>,
    track: Option<f64>,
    vertical_rate: Option<i16>,
    ias: Option<i16>,
    tas: Option<i16>,
    mach: Option<f64>,
    roll: Option<f64>,
    heading: Option<f64>,
    vrate_barometric: Option<i16>,
    vrate_inertial: Option<i16>,
    selected_altitude: Option<i32>,
    selected_altitude_fms: Option<i32>,
    nacp: Option<i8>,
    metadata: Vec<SensorMetadata>,
}

fn micros(timestamp: f64) -> i64 {
    (timestamp * 1e6).round() as i64
}

/// DF20 and DF21 selectors are distinct types with the same fields.
macro_rules! comm_b {
    ($row:ident, $bds:ident) => {
        let registers: Vec<&str> = [
            ("05", $bds.bds05.is_some()),
            ("10", $bds.bds10.is_some()),
            ("17", $bds.bds17.is_some()),
            ("18", $bds.bds18.is_some()),
            ("19", $bds.bds19.is_some()),
            ("20", $bds.bds20.is_some()),
            ("21", $bds.bds21.is_some()),
            ("30", $bds.bds30.is_some()),
            ("40", $bds.bds40.is_some()),
            ("44", $bds.bds44.is_some()),
            ("45", $bds.bds45.is_some()),
            ("50", $bds.bds50.is_some()),
            ("60", $bds.bds60.is_some()),
            ("65", $bds.bds65.is_some()),
        ]
        .into_iter()
        .filter_map(|(code, present)| present.then_some(code))
        .collect();
        if !registers.is_empty() {
            $row.bds = Some(registers.join(","));
        }
        if let Some(bds20) = &$bds.bds20 {
            $row.callsign = bds20.callsign.clone();
        }
        if let Some(bds40) = &$bds.bds40 {
            $row.selected_altitude = bds40.selected_altitude_mcp.map(i32::from);
            $row.selected_altitude_fms =
                bds40.selected_altitude_fms.map(i32::from);
        }
        if let Some(bds50) = &$bds.bds50 {
            $row.roll = bds50.roll_angle;
            $row.track = bds50.track_angle;
            $row.groundspeed = bds50.groundspeed.map(f64::from);
            $row.tas = bds50.true_airspeed.map(|v| v as i16);
        }
        if let Some(bds60) = &$bds.bds60 {
            $row.heading = bds60.magnetic_heading;
            $row.ias = bds60.indicated_airspeed.map(|v| v as i16);
            $row.mach = bds60.mach_number;
            $row.vrate_barometric = bds60.barometric_altitude_rate;
            $row.vrate_inertial = bds60.inertial_vertical_velocity;
        }
    };
}

impl From<&TimedMessage> for Row {
    fn from(msg: &TimedMessage) -> Self {
        let mut row = Row {
            timestamp: micros(msg.timestamp),
            frame: msg.frame.clone(),
            metadata: msg.metadata.clone(),
            ..Default::default()
        };
        let Some(message) = &msg.message else {
            return row;
        };
        row.icao24 = message.icao24();
        let df = match &message.df {
            ShortAirAirSurveillance { ac, .. } => {
                row.altitude = ac.0;
                0
            }
            SurveillanceAltitudeReply { ac, .. } => {
                row.altitude = ac.0;
                4
            }
            SurveillanceIdentityReply { id, .. } => {
                row.squawk = Some(id.to_string());
                5
            }
            AllCallReply { .. } => 11,
            LongAirAirSurveillance { ac, .. } => {
                row.altitude = ac.0;
                16
            }
            ExtendedSquitterADSB(adsb) => {
                row.extended_squitter(&adsb.message);
                17
            }
            ExtendedSquitterTisB { cf, .. } => {
                row.tisb = Some(format!("{:?}", cf.field_type));
                row.extended_squitter(&cf.me);
                if let Some(coarse) = &cf.coarse {
                    row.altitude = coarse.alt;
                    row.latitude = coarse.latitude;
                    row.longitude = coarse.longitude;
                    row.track = coarse.track;
                    row.groundspeed = coarse.groundspeed;
                }
                18
            }
            ExtendedSquitterMilitary { .. } => 19,
            CommBAltitudeReply { ac, bds, .. } => {
                row.altitude = ac.0;
                comm_b!(row, bds);
                20
            }
            CommBIdentityReply { id, bds, .. } => {
                row.squawk = Some(id.to_string());
                comm_b!(row, bds);
                21
            }
            CommDExtended { .. } => 24,
        };
        row.df = Some(df);
        row
    }
}

impl Row {
    fn extended_squitter(&mut self, me: &ME) {
        let bds = match me {
            ME::BDS05 { inner, .. } => {
                self.latitude = inner.latitude;
                self.longitude = inner.longitude;
                self.altitude = inner.alt;
                "05"
            }
            ME::BDS06 { inner, .. } => {
                self.latitude = inner.latitude;
                self.longitude = inner.longitude;
                self.groundspeed = inner.groundspeed;
                self.track = inner.track;
                "06"
            }
            ME::BDS08 { inner, .. } => {
                self.callsign = Some(inner.callsign.to_string());
                "08"
            }
            ME::BDS09(bds09) => {
                self.vertical_rate = bds09.vertical_rate;
                let airspeed = match &bds09.velocity {
                    GroundSpeedDecoding(spd) => {
                        self.groundspeed = spd.groundspeed;
                        self.track = spd.track;
                        None
                    }
                    AirspeedSubsonic(spd) => {
                        self.heading = spd.heading;
                        Some((&spd.airspeed_type, spd.airspeed))
                    }
                    AirspeedSupersonic(spd) => {
                        self.heading = spd.heading.map(f64::from);
                        Some((&spd.airspeed_type, spd.airspeed))
                    }
                    _ => None,
                };
                match airspeed {
                    Some((IAS, value)) => self.ias = value.map(|v| v as i16),
                    Some((TAS, value)) => self.tas = value.map(|v| v as i16),
                    None => {}
                }
                "09"
            }
            ME::BDS61(bds61) => {
                self.squawk = Some(bds61.squawk.to_string());
                "61"
            }
            ME::BDS62(bds62) => {
                self.selected_altitude = bds62.selected_altitude.map(i32::from);
                self.nacp = Some(bds62.nac_p as i8);
                "62"
            }
            ME::BDS65(bds65) => {
                let nacp = match bds65 {
                    AircraftOperationStatus::Airborne(st) => {
                        match &st.version {
                            ADSBVersionAirborne::DOC9871AppendixB(v) => {
                                Some(v.nac_p)
                            }
                            ADSBVersionAirborne::DOC9871AppendixC(v) => {
                                Some(v.nac_p)
                            }
                            _ => None,
                        }
                    }
                    AircraftOperationStatus::Surface(st) => match &st.version {
                        ADSBVersionSurface::DOC9871AppendixB(v) => {
                            Some(v.nac_p)
                        }
                        ADSBVersionSurface::DOC9871AppendixC(v) => {
                            Some(v.nac_p)
                        }
                        _ => None,
                    },
                    _ => None,
                };
                self.nacp = nacp.map(|v| v as i8);
                "65"
            }
            // Same names as in the JSON output
            ME::NoPosition(_) => "NoPosition",
            ME::Reserved0(_) => "id23",
            ME::SurfaceSystemStatus(_) => "id24",
            ME::Reserved1 { .. } => "id25_27",
            ME::AircraftOperationalCoordination(_) => "id30",
        };
        self.bds = Some(bds.to_string());
    }
}

fn utc() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
}

fn metadata_fields() -> Fields {
    vec![
        Field::new("system_timestamp", utc(), false),
        Field::new("gnss_timestamp", utc(), true),
        Field::new("nanoseconds", DataType::Int64, true),
        Field::new("rssi", DataType::Float32, true),
        Field::new("snr", DataType::Float32, true),
        Field::new("serial", DataType::Decimal128(20, 0), false),
        Field::new("name", DataType::Utf8, true),
    ]
    .into()
}

fn metadata_item() -> Arc<Field> {
    Arc::new(Field::new(
        "element",
        DataType::Struct(metadata_fields()),
        false,
    ))
}

/// Only types supported by Delta Lake, i.e. no unsigned integers: serial
/// numbers use all 64 bits and are stored as decimals.
pub fn schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("timestamp", utc(), false),
        Field::new("frame", DataType::Binary, false),
        Field::new("icao24", DataType::Utf8, true),
        Field::new("df", DataType::Int8, true),
        Field::new("tisb", DataType::Utf8, true),
        Field::new("bds", DataType::Utf8, true),
        Field::new("callsign", DataType::Utf8, true),
        Field::new("squawk", DataType::Utf8, true),
        Field::new("altitude", DataType::Int32, true),
        Field::new("latitude", DataType::Float64, true),
        Field::new("longitude", DataType::Float64, true),
        Field::new("groundspeed", DataType::Float64, true),
        Field::new("track", DataType::Float64, true),
        Field::new("vertical_rate", DataType::Int16, true),
        Field::new("ias", DataType::Int16, true),
        Field::new("tas", DataType::Int16, true),
        Field::new("mach", DataType::Float64, true),
        Field::new("roll", DataType::Float64, true),
        Field::new("heading", DataType::Float64, true),
        Field::new("vrate_barometric", DataType::Int16, true),
        Field::new("vrate_inertial", DataType::Int16, true),
        Field::new("selected_altitude", DataType::Int32, true),
        Field::new("selected_altitude_fms", DataType::Int32, true),
        Field::new("nacp", DataType::Int8, true),
        Field::new("metadata", DataType::List(metadata_item()), false),
    ]))
}

fn metadata_array(rows: &[Row]) -> Result<ArrayRef, ArrowError> {
    let all = || rows.iter().flat_map(|r| r.metadata.iter());
    let columns: Vec<ArrayRef> = vec![
        Arc::new(
            TimestampMicrosecondArray::from_iter_values(
                all().map(|m| micros(m.system_timestamp)),
            )
            .with_timezone("UTC"),
        ),
        Arc::new(
            TimestampMicrosecondArray::from_iter(
                all().map(|m| m.gnss_timestamp.map(micros)),
            )
            .with_timezone("UTC"),
        ),
        Arc::new(Int64Array::from_iter(
            all().map(|m| m.nanoseconds.map(|v| v as i64)),
        )),
        Arc::new(Float32Array::from_iter(all().map(|m| m.rssi))),
        Arc::new(Float32Array::from_iter(all().map(|m| m.snr))),
        Arc::new(
            Decimal128Array::from_iter_values(
                all().map(|m| i128::from(m.serial)),
            )
            .with_precision_and_scale(20, 0)?,
        ),
        Arc::new(StringArray::from_iter(all().map(|m| m.name.as_deref()))),
    ];
    let values = StructArray::try_new(metadata_fields(), columns, None)?;
    let offsets =
        OffsetBuffer::from_lengths(rows.iter().map(|r| r.metadata.len()));
    Ok(Arc::new(ListArray::try_new(
        metadata_item(),
        offsets,
        Arc::new(values),
        None,
    )?))
}

/// Convert rows to the columns of [`schema`].
pub fn record_batch(rows: &[Row]) -> Result<RecordBatch, ArrowError> {
    macro_rules! column {
        ($array:ty, $field:ident) => {
            Arc::new(<$array>::from_iter(rows.iter().map(|r| r.$field)))
                as ArrayRef
        };
    }
    macro_rules! text {
        ($field:ident) => {
            Arc::new(StringArray::from_iter(
                rows.iter().map(|r| r.$field.as_deref()),
            )) as ArrayRef
        };
    }
    RecordBatch::try_new(
        schema(),
        vec![
            Arc::new(
                TimestampMicrosecondArray::from_iter_values(
                    rows.iter().map(|r| r.timestamp),
                )
                .with_timezone("UTC"),
            ),
            Arc::new(BinaryArray::from_iter_values(
                rows.iter().map(|r| &r.frame),
            )),
            text!(icao24),
            column!(Int8Array, df),
            text!(tisb),
            text!(bds),
            text!(callsign),
            text!(squawk),
            column!(Int32Array, altitude),
            column!(Float64Array, latitude),
            column!(Float64Array, longitude),
            column!(Float64Array, groundspeed),
            column!(Float64Array, track),
            column!(Int16Array, vertical_rate),
            column!(Int16Array, ias),
            column!(Int16Array, tas),
            column!(Float64Array, mach),
            column!(Float64Array, roll),
            column!(Float64Array, heading),
            column!(Int16Array, vrate_barometric),
            column!(Int16Array, vrate_inertial),
            column!(Int32Array, selected_altitude),
            column!(Int32Array, selected_altitude_fms),
            column!(Int8Array, nacp),
            metadata_array(rows)?,
        ],
    )
}

/// Compression, encodings and versions, common to all files.
pub fn properties() -> WriterProperties {
    let key_value =
        |key: &str, value: String| KeyValue::new(key.to_string(), Some(value));
    let mut builder = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![
            key_value("jet1090.version", env!("CARGO_PKG_VERSION").to_string()),
            key_value("jet1090.schema_version", SCHEMA_VERSION.to_string()),
        ]))
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
        .set_column_dictionary_enabled(ColumnPath::from("frame"), false);
    // Timestamps are almost sorted: store differences
    for path in [
        vec!["timestamp"],
        vec!["metadata", "list", "element", "system_timestamp"],
        vec!["metadata", "list", "element", "gnss_timestamp"],
        vec!["metadata", "list", "element", "nanoseconds"],
    ] {
        let path =
            ColumnPath::new(path.into_iter().map(String::from).collect());
        builder = builder
            .set_column_dictionary_enabled(path.clone(), false)
            .set_column_encoding(path, Encoding::DELTA_BINARY_PACKED);
    }
    builder.build()
}
