use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use rs1090::prelude::*;

#[cfg(feature = "sdr")]
use rs1090::source::iqread;
#[cfg(feature = "sero")]
use rs1090::source::sero;
#[cfg(feature = "ssh")]
use rs1090::source::ssh::{TunnelledTcp, TunnelledWebsocket};

#[cfg(feature = "airspy")]
use desperado::airspy::{
    AirspyConfig, AirspyGainMode, DeviceSelector as AirspyDeviceSelector,
};
#[cfg(feature = "hackrf")]
use desperado::hackrf::HackRfConfig;
#[cfg(feature = "rtlsdr")]
use desperado::rtlsdr::{DeviceSelector, RtlSdrConfig};
#[cfg(feature = "sdr")]
use desperado::sdr::FilePath;
#[cfg(feature = "soapy")]
use desperado::sdr::SoapyPath;
#[cfg(feature = "airspy")]
use desperado::sdr::{parse_airspy_serial, AirspyDeviceConfig, AirspyPath};
#[cfg(feature = "hackrf")]
use desperado::sdr::{HackrfDeviceConfig, HackrfPath};
#[cfg(feature = "rtlsdr")]
use desperado::sdr::{RtlSdrDeviceConfig, RtlSdrPath};
#[cfg(feature = "soapy")]
use desperado::soapy::SoapyConfig;
#[cfg(any(
    feature = "rtlsdr",
    feature = "soapy",
    feature = "hackrf",
    feature = "airspy"
))]
use desperado::DeviceConfig;
#[cfg(feature = "sdr")]
use desperado::Gain;
#[cfg(feature = "sdr")]
use desperado::IqAsyncSource;
#[cfg(feature = "hackrf")]
use desperado::{GainElement, GainElementName};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::Sender;
#[cfg(any(
    feature = "rtlsdr",
    feature = "airspy",
    feature = "hackrf",
    feature = "soapy"
))]
use tokio::time::{sleep, Duration};
use tracing::error;
#[cfg(feature = "sdr")]
use tracing::warn;
use url::Url;

use crate::health::{self, SharedHealth, SourceStatus};

#[cfg(feature = "sdr")]
const MODES_FREQ: f64 = 1.09e9;
#[cfg(feature = "sdr")]
const RATE_2_4M: f64 = 2.4e6;
#[cfg(feature = "sdr")]
const RATE_6M: f64 = 6.0e6;

#[cfg(feature = "sdr")]
#[derive(Debug)]
struct IqFileParameters {
    sample_rate: f64,
    format: desperado::IqFormat,
    capture_start: Option<std::time::SystemTime>,
}

#[cfg(feature = "sdr")]
fn iq_file_parameters(
    path: &std::path::Path,
    explicit_rate: Option<f64>,
    explicit_format: Option<&str>,
) -> Result<IqFileParameters, String> {
    // Filename metadata does not make a container file a raw IQ stream.
    let uncompressed = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zst"))
    {
        path.with_extension("")
    } else {
        path.to_path_buf()
    };
    if uncompressed
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        return Err("WAV IQ containers are not supported by this raw IQ reader; convert to raw IQ first".into());
    }
    let metadata = desperado::capture::parse_capture_filename(&uncompressed);
    if let Some(center) = metadata.and_then(|m| m.center_freq_hz) {
        if f64::from(center) != MODES_FREQ {
            return Err(format!("IQ capture center frequency is {center} Hz, expected {MODES_FREQ} Hz; frequency shifting is not supported"));
        }
    }
    let sample_rate = explicit_rate
        .or_else(|| metadata.and_then(|m| m.sample_rate_hz.map(f64::from)))
        .unwrap_or(RATE_2_4M);
    if !matches!(sample_rate, RATE_2_4M | RATE_6M) {
        return Err(format!("Unsupported IQ sample rate: {sample_rate} (supported: 2400000, 6000000); resampling is not performed"));
    }
    let format = match explicit_format {
        Some(value) => value
            .parse()
            .map_err(|error| format!("Invalid IQ format '{value}': {error}"))?,
        None => metadata
            .and_then(|m| m.format)
            .unwrap_or(desperado::IqFormat::Cu8),
    };
    Ok(IqFileParameters {
        sample_rate,
        format,
        capture_start: metadata.and_then(|m| m.start),
    })
}

#[cfg(feature = "rtlsdr")]
const RTLSDR_GAIN: f64 = 49.6;

#[cfg(any(
    feature = "rtlsdr",
    feature = "soapy",
    feature = "hackrf",
    feature = "airspy"
))]
const SDR_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
#[cfg(any(
    feature = "rtlsdr",
    feature = "soapy",
    feature = "hackrf",
    feature = "airspy"
))]
const SDR_MAX_BACKOFF: Duration = Duration::from_secs(30);

#[cfg(any(
    feature = "rtlsdr",
    feature = "soapy",
    feature = "hackrf",
    feature = "airspy"
))]
#[allow(clippy::too_many_arguments)]
async fn supervise_sdr(
    config: DeviceConfig,
    tx: Sender<TimedMessage>,
    serial: u64,
    rate: f64,
    name: Option<String>,
    mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
    health: SharedHealth,
    source_label: String,
) {
    let mut backoff = SDR_INITIAL_BACKOFF;
    let mut first_attempt = true;

    loop {
        health::set_source_status(
            &health,
            &source_label,
            if first_attempt {
                SourceStatus::Connecting
            } else {
                SourceStatus::Reconnecting
            },
        );
        first_attempt = false;

        let source = tokio::select! {
            result = IqAsyncSource::from_device_config(&config) => result,
            _ = shutdown_rx.recv() => return,
        };
        let source = match source {
            Ok(source) => {
                health::set_source_status(
                    &health,
                    &source_label,
                    SourceStatus::Healthy,
                );
                source
            }
            Err(error) => {
                health::set_source_status(
                    &health,
                    &source_label,
                    SourceStatus::Reconnecting,
                );
                warn!(source = source_label, error = %error, "Failed to open SDR source; retrying in {backoff:?}");
                tokio::select! {
                    _ = sleep(backoff) => {},
                    _ = shutdown_rx.recv() => return,
                }
                backoff = (backoff * 2).min(SDR_MAX_BACKOFF);
                continue;
            }
        };

        let mut source = source;
        let started = tokio::time::Instant::now();
        let outcome = tokio::select! {
            result = iqread::receiver_with_stats(
                tx.clone(),
                &mut source,
                serial,
                rate,
                name.clone(),
                |stats| health::set_demod_stats(&health, serial, stats),
            ) => Some(result),
            _ = shutdown_rx.recv() => None,
        };
        if let Err(error) = source.stop().await {
            warn!(source = source_label, error = %error, "Failed to stop SDR source cleanly");
        }
        let Some(outcome) = outcome else { return };
        match outcome {
            Ok(()) => return,
            Err(error) => {
                // Keep waiting longer if the device opens but fails right away
                if started.elapsed() >= SDR_MAX_BACKOFF {
                    backoff = SDR_INITIAL_BACKOFF;
                }
                health::set_source_status(
                    &health,
                    &source_label,
                    SourceStatus::Reconnecting,
                );
                warn!(source = source_label, error = %error, "SDR stream ended; retrying in {backoff:?}");
                tokio::select! {
                    _ = sleep(backoff) => {},
                    _ = shutdown_rx.recv() => return,
                }
                backoff = (backoff * 2).min(SDR_MAX_BACKOFF);
            }
        }
    }
}

/// A structure to describe the endpoint to access data.
///
/// - The most basic one is a TCP Beast format endpoint (port 30005 for dump1090,
///   port 10003 for Radarcape devices, etc.)
/// - If the sensor is not accessible, it is common practice to redirect the
///   Beast feed to a UDP endpoint on another IP address. There is a dedicated
///   setting on Radarcape devices; otherwise, see socat.
/// - When the Beast format is sent as UDP, it can be dispatched again as a
///   websocket service: see wsbroad.
///
/// ## Example code for setting things up
///
/// - Example of socat command to redirect TCP output to UDP endpoint:\
///   `socat TCP:localhost:30005 UDP-DATAGRAM:1.2.3.4:5678`
///
/// - Example of wsbroad command:\
///   `wsbroad 0.0.0.0:9876`
///
/// - Then, redirect the data:\
///   `websocat -b -u udp-l:127.0.0.1:5678 ws://0.0.0.0:9876/5678`
///
/// - Check data is coming:\
///   `websocat ws://localhost:9876/5678`
///
/// For Sero Systems, check documentation at <https://doc.sero-systems.de/api/>

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressStruct {
    address: String,
    port: u16,
    jump: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AddressPath {
    Short(String),
    Long(AddressStruct),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebsocketStruct {
    //address: String,
    //port: u16,
    url: String,
    jump: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WebsocketPath {
    Short(String),
    Long(WebsocketStruct),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Address {
    /// Address to a TCP feed for Beast format (typically port 10003 or 30005), e.g. `localhost:10003`
    Tcp(AddressPath),
    /// Address to a UDP feed for Beast format (socat or dedicated configuration in jetvision interface), e.g. `:1234`
    Udp(String),
    /// Address to a websocket feed, e.g. `ws://localhost:9876/1234`
    Websocket(WebsocketPath),
    /// An IQ file recorded from an SDR, e.g. `file://~/adsb.iq`
    #[cfg(feature = "sdr")]
    File(FilePath),
    /// An RTL-SDR device, e.g. `rtlsdr://` or `rtlsdr://serial=00000001`
    #[cfg(feature = "rtlsdr")]
    Rtlsdr(RtlSdrPath),
    /// An Airspy device, e.g. `airspy://` or `airspy://serial=0x35AC63DC2D8C7A4F`
    #[cfg(feature = "airspy")]
    Airspy(AirspyPath),
    /// A HackRF device, e.g. `hackrf://` or `hackrf://0`
    #[cfg(feature = "hackrf")]
    Hackrf(HackrfPath),
    /// A SoapySDR device, e.g. `soapy://driver=rtlsdr`
    #[cfg(feature = "soapy")]
    Soapy(SoapyPath),
    /// A token-based access to Sero Systems (require feature `sero`).
    Sero(SeroParams),
}

/**
 * Describe sources of raw ADS-B data.
 *
 * Several sensors can be behind a single source of data.
 * Optionally, give it a name (an alias) to spot it easily in decoded data.
 */
#[derive(Debug, Clone, Serialize)]
pub struct Source {
    /// The address to the raw ADS-B data feed
    #[serde(flatten)]
    pub address: Address,
    /// An (optional) alias for the source name (only for single sensors)
    pub name: Option<String>,
    /// Latitude of the source (alternative to airport)
    pub latitude: Option<f64>,
    /// Longitude of the source (alternative to airport)
    pub longitude: Option<f64>,
    /// Airport code to set latitude/longitude (alternative to explicit coordinates)
    pub airport: Option<String>,
    /// Localize the source of data, altitude (in m, WGS84 height)
    pub altitude: Option<f64>,
    /// Gain setting for SDR devices (RTL-SDR/Soapy default: 49.6, Airspy default: 50, the maximum)
    #[cfg(feature = "sdr")]
    pub gain: Option<Gain>,
    /// Sample rate in Hz (2.4e6 or 6.0e6, default: 2.4e6)
    #[cfg(feature = "sdr")]
    pub sample_rate: Option<f64>,
    /// Enable bias-tee to power external LNA (RTL-SDR, SoapySDR, Airspy, and HackRF, default: false)
    #[cfg(any(
        feature = "rtlsdr",
        feature = "soapy",
        feature = "airspy",
        feature = "hackrf"
    ))]
    pub bias_tee: Option<bool>,
    /// IQ file format (cu8, cs8, cs16, default: cu8 for RTL-SDR compatibility)
    #[cfg(feature = "sdr")]
    pub iq_format: Option<String>,
}

// Custom deserializer to validate mutually exclusive fields
impl<'de> Deserialize<'de> for Source {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de;

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SourceHelper {
            #[serde(flatten)]
            address: Address,
            name: Option<String>,
            latitude: Option<f64>,
            longitude: Option<f64>,
            airport: Option<String>,
            altitude: Option<f64>,
            #[cfg(feature = "sdr")]
            gain: Option<Gain>,
            #[cfg(feature = "sdr")]
            sample_rate: Option<f64>,
            #[cfg(any(
                feature = "rtlsdr",
                feature = "soapy",
                feature = "airspy",
                feature = "hackrf"
            ))]
            bias_tee: Option<bool>,
            #[cfg(feature = "sdr")]
            iq_format: Option<String>,
        }

        let helper = SourceHelper::deserialize(deserializer)?;

        // Validate mutually exclusive position fields
        let has_coords =
            helper.latitude.is_some() || helper.longitude.is_some();
        let has_airport = helper.airport.is_some();

        if has_coords && has_airport {
            return Err(de::Error::custom(
                "Cannot specify both airport and latitude/longitude. Use either airport code OR explicit coordinates, not both.",
            ));
        }

        // Validate that if one coordinate is provided, both must be provided
        if helper.latitude.is_some() != helper.longitude.is_some() {
            return Err(de::Error::custom(
                "Both latitude and longitude must be specified together",
            ));
        }

        // Validate that device-level gain params and source-level gain are not both set
        #[cfg(feature = "sdr")]
        if helper.gain.is_some() {
            #[cfg(feature = "airspy")]
            if let Address::Airspy(ref path) = helper.address {
                let has_element_gains = path.config.lna_gain.is_some()
                    || path.config.mixer_gain.is_some()
                    || path.config.vga_gain.is_some();
                if has_element_gains {
                    return Err(de::Error::custom(
                        "Cannot specify both `gain` (source level) and per-element gains \
                         (`lna_gain`, `mixer_gain`, `vga_gain`) inside `airspy = {{ ... }}`. \
                         Use one or the other.",
                    ));
                }
            }
            #[cfg(feature = "hackrf")]
            if let Address::Hackrf(ref path) = helper.address {
                let has_element_gains = path.config.lna_gain.is_some()
                    || path.config.vga_gain.is_some();
                if has_element_gains {
                    return Err(de::Error::custom(
                        "Cannot specify both `gain` (source level) and per-element gains \
                         (`lna_gain`, `vga_gain`) inside `hackrf = {{ ... }}`. \
                         Use one or the other.",
                    ));
                }
            }
        }

        Ok(Source {
            address: helper.address,
            name: helper.name,
            latitude: helper.latitude,
            longitude: helper.longitude,
            airport: helper.airport,
            altitude: helper.altitude,
            #[cfg(feature = "sdr")]
            gain: helper.gain,
            #[cfg(feature = "sdr")]
            sample_rate: helper.sample_rate,
            #[cfg(any(
                feature = "rtlsdr",
                feature = "soapy",
                feature = "airspy",
                feature = "hackrf"
            ))]
            bias_tee: helper.bias_tee,
            #[cfg(feature = "sdr")]
            iq_format: helper.iq_format,
        })
    }
}

impl Source {
    /// Get the position reference, resolving airport code if needed
    pub fn reference(&self) -> Option<Position> {
        if let (Some(lat), Some(lon)) = (self.latitude, self.longitude) {
            Some(Position {
                latitude: lat,
                longitude: lon,
            })
        } else if let Some(ref airport) = self.airport {
            Position::from_str(airport).ok()
        } else {
            None
        }
    }
}

fn build_serial(input: &str) -> u64 {
    // Create a hasher
    let mut hasher = DefaultHasher::new();
    // Hash the string
    input.hash(&mut hasher);
    // Get the hash as a u64
    hasher.finish()
}

impl FromStr for Source {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.replace("@", "?"); // retro-compatibility
        let default_tcp = Url::parse("tcp://").unwrap();

        let url = default_tcp.join(&s).map_err(|e| e.to_string())?;

        let address = match url.scheme() {
            "tcp" => Address::Tcp(AddressPath::Short(format!(
                "{}:{}",
                url.host_str().unwrap_or("0.0.0.0"),
                match url.host() {
                    Some(_) => url.port_or_known_default().unwrap_or(10003),
                    None => {
                        // deals with ":4003?LFBO" (parsed as "tcp:///:4003?LFBO")
                        url.path()
                            .strip_prefix("/:")
                            .unwrap()
                            .parse::<u16>()
                            .expect("A port number was expected")
                    }
                }
            ))),
            "udp" => Address::Udp(format!(
                "{}:{}",
                url.host_str().unwrap_or("0.0.0.0"),
                url.port_or_known_default().unwrap()
            )),
            #[cfg(feature = "rtlsdr")]
            "rtlsdr" => {
                // Parse CLI argument and convert to structured config
                let device_str = url.host_str().unwrap_or("");

                let config = if device_str.is_empty() {
                    // Default to device 0
                    RtlSdrDeviceConfig {
                        device: Some(0),
                        serial: None,
                        manufacturer: None,
                        product: None,
                    }
                } else if let Ok(idx) = device_str.parse::<usize>() {
                    // Numeric string -> device index
                    RtlSdrDeviceConfig {
                        device: Some(idx),
                        serial: None,
                        manufacturer: None,
                        product: None,
                    }
                } else if let Some(serial) = device_str.strip_prefix("serial=")
                {
                    // Serial number format
                    RtlSdrDeviceConfig {
                        device: None,
                        serial: Some(serial.to_string()),
                        manufacturer: None,
                        product: None,
                    }
                } else {
                    // Unknown format, warn and default to device 0
                    eprintln!(
                        "WARNING: Unrecognized RTL-SDR device format: '{}'\n\
                         Expected device index (0, 1, 2, ...) or 'serial=XXXXXXXX'.\n\
                         Defaulting to device 0.",
                        device_str
                    );
                    RtlSdrDeviceConfig {
                        device: Some(0),
                        serial: None,
                        manufacturer: None,
                        product: None,
                    }
                };

                Address::Rtlsdr(RtlSdrPath { config })
            }
            #[cfg(feature = "airspy")]
            "airspy" => {
                // Parse CLI argument and convert to structured config
                let device_str = url.host_str().unwrap_or("");

                let config = if device_str.is_empty() {
                    AirspyDeviceConfig {
                        device: Some(0),
                        serial: None,
                        lna_gain: None,
                        mixer_gain: None,
                        vga_gain: None,
                    }
                } else if let Ok(idx) = device_str.parse::<usize>() {
                    AirspyDeviceConfig {
                        device: Some(idx),
                        serial: None,
                        lna_gain: None,
                        mixer_gain: None,
                        vga_gain: None,
                    }
                } else if let Some(serial) = device_str.strip_prefix("serial=")
                {
                    AirspyDeviceConfig {
                        device: None,
                        serial: Some(serial.to_string()),
                        lna_gain: None,
                        mixer_gain: None,
                        vga_gain: None,
                    }
                } else {
                    eprintln!(
                        "WARNING: Unrecognized Airspy device format: '{}'\n\
                         Expected device index (0, 1, 2, ...) or 'serial=...'.\n\
                         Defaulting to device 0.",
                        device_str
                    );
                    AirspyDeviceConfig {
                        device: Some(0),
                        serial: None,
                        lna_gain: None,
                        mixer_gain: None,
                        vga_gain: None,
                    }
                };

                Address::Airspy(AirspyPath { config })
            }
            #[cfg(feature = "hackrf")]
            "hackrf" => {
                // Parse CLI argument and convert to structured config
                let device_str = url.host_str().unwrap_or("");

                let config = if device_str.is_empty() {
                    HackrfDeviceConfig {
                        device: Some(0),
                        lna_gain: None,
                        vga_gain: None,
                        amp_enable: None,
                        freq_offset_hz: None,
                    }
                } else if let Ok(idx) = device_str.parse::<usize>() {
                    HackrfDeviceConfig {
                        device: Some(idx),
                        lna_gain: None,
                        vga_gain: None,
                        amp_enable: None,
                        freq_offset_hz: None,
                    }
                } else {
                    eprintln!(
                        "WARNING: Unrecognized HackRF device format: '{}' \n\
                         Expected device index (0, 1, 2, ...).\n\
                         Defaulting to device 0.",
                        device_str
                    );
                    HackrfDeviceConfig {
                        device: Some(0),
                        lna_gain: None,
                        vga_gain: None,
                        amp_enable: None,
                        freq_offset_hz: None,
                    }
                };

                Address::Hackrf(HackrfPath { config })
            }
            #[cfg(feature = "soapy")]
            "soapy" => {
                // soapy://driver=rtlsdr
                let args = url.host_str().unwrap_or("");
                Address::Soapy(SoapyPath {
                    soapy: args.to_string(),
                })
            }
            #[cfg(feature = "sdr")]
            "file" => {
                // file:///path/to/file.iq or file://~/adsb.iq
                let path = if let Some(host) = url.host_str() {
                    // file://~/adsb.iq -> host is "~", path is "/adsb.iq"
                    format!("{}{}", host, url.path())
                } else {
                    // file:///absolute/path.iq
                    url.path().to_string()
                };
                Address::File(FilePath { file: path })
            }
            "ws" => Address::Websocket(WebsocketPath::Short(format!(
                "ws://{}:{}/{}",
                url.host_str().unwrap_or("0.0.0.0"),
                url.port_or_known_default().unwrap(),
                url.path().strip_prefix("/").unwrap()
            ))),
            _ => return Err("unsupported scheme".to_string()),
        };

        let mut source = Source {
            address,
            name: None,
            latitude: None,
            longitude: None,
            airport: None,
            altitude: None,
            #[cfg(feature = "sdr")]
            gain: None,
            #[cfg(feature = "sdr")]
            sample_rate: None,
            #[cfg(any(
                feature = "rtlsdr",
                feature = "soapy",
                feature = "airspy",
                feature = "hackrf"
            ))]
            bias_tee: None,
            #[cfg(feature = "sdr")]
            iq_format: None,
        };

        if let Some(query) = url.query() {
            // Parse query parameters
            // Supports: ?LFBO, ?gain=40, ?LFBO&gain=40, ?gain=40&LFBO
            let mut airport_code = None;

            for param in query.split('&') {
                #[cfg(feature = "sdr")]
                if let Some(gain_str) = param.strip_prefix("gain=") {
                    // Parse gain value
                    if let Ok(gain_val) = gain_str.parse::<f64>() {
                        source.gain = Some(Gain::Manual(gain_val));
                    }
                }
                #[cfg(any(
                    feature = "rtlsdr",
                    feature = "soapy",
                    feature = "airspy",
                    feature = "hackrf"
                ))]
                if let Some(bias_str) = param.strip_prefix("bias_tee=") {
                    // Parse bias_tee value (true/false, 1/0, yes/no)
                    source.bias_tee = match bias_str.to_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => Some(true),
                        "false" | "0" | "no" | "off" => Some(false),
                        _ => None, // Invalid value, ignore
                    };
                }
                #[cfg(feature = "sdr")]
                if let Some(format_str) = param.strip_prefix("format=") {
                    // Parse IQ format (cu8, cs8, cs16, cf32)
                    source.iq_format = Some(format_str.to_string());
                }

                if !param.is_empty() {
                    // Assume it's an airport code if not a key=value parameter
                    if !param.contains('=') {
                        airport_code = Some(param);
                    }
                }
            }

            // Try to parse airport code if found
            if let Some(code) = airport_code {
                if let Ok(pos) = Position::from_str(code) {
                    source.latitude = Some(pos.latitude);
                    source.longitude = Some(pos.longitude);
                }
            }
        };

        Ok(source)
    }
}

impl Source {
    /// Label the feed independently of the individual sensors it contains.
    pub fn health_label(&self) -> String {
        self.name.clone().unwrap_or_else(|| match &self.address {
            Address::Sero(params) => {
                // Distinguish subscriptions without exposing tokens in the UI.
                let mut hasher = DefaultHasher::new();
                params.hash(&mut hasher);
                format!("SeRo-{:016x}", hasher.finish())
            }
            _ => format!("source-{:016x}", self.serial()),
        })
    }

    pub fn serial(&self) -> u64 {
        match &self.address {
            Address::Tcp(address) => {
                let name = match address {
                    AddressPath::Short(s) => s.clone(),
                    AddressPath::Long(AddressStruct {
                        address, port, ..
                    }) => {
                        format!("{address}:{port}")
                    }
                };
                build_serial(&name)
            }
            Address::Udp(name) => build_serial(name),
            Address::Websocket(address) => {
                let name = match address {
                    WebsocketPath::Short(s) => s.clone(),
                    WebsocketPath::Long(WebsocketStruct { url, .. }) => {
                        url.clone()
                    }
                };
                build_serial(&name)
            }
            #[cfg(feature = "sdr")]
            Address::File(file_path) => {
                build_serial(&format!("file:{}", file_path.file))
            }
            #[cfg(feature = "rtlsdr")]
            Address::Rtlsdr(path) => {
                let device_str = if let Some(idx) = path.config.device {
                    idx.to_string()
                } else if let Some(ref serial) = path.config.serial {
                    format!("serial={}", serial)
                } else {
                    "0".to_string()
                };
                build_serial(&format!("rtlsdr:{}", device_str))
            }
            #[cfg(feature = "airspy")]
            Address::Airspy(path) => {
                let device_str = if let Some(idx) = path.config.device {
                    idx.to_string()
                } else if let Some(ref serial) = path.config.serial {
                    format!("serial={serial}")
                } else {
                    "0".to_string()
                };
                build_serial(&format!("airspy:{device_str}"))
            }
            #[cfg(feature = "hackrf")]
            Address::Hackrf(path) => {
                let device_str = if let Some(idx) = path.config.device {
                    idx.to_string()
                } else {
                    "0".to_string()
                };
                build_serial(&format!("hackrf:{device_str}"))
            }
            #[cfg(feature = "soapy")]
            Address::Soapy(soapy_path) => {
                build_serial(&format!("soapy:{}", soapy_path.soapy))
            }
            Address::Sero(_) => 0,
        }
    }

    /**
     * Start an async task that listens to data and redirects it to a queue.
     * Messages will have a serial number and a name attached.
     *
     * The next step will be deduplication.
     *
     * Returns a JoinHandle to the spawned task for graceful shutdown coordination.
     */
    pub fn receiver(
        &self,
        tx: Sender<TimedMessage>,
        serial: u64,
        name: Option<String>,
        mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
        health: SharedHealth,
        clock_grids: rs1090::dedup::ClockGrids,
    ) -> tokio::task::JoinHandle<()> {
        let source_label = self.health_label();
        match &self.address {
            #[cfg(feature = "rtlsdr")]
            Address::Rtlsdr(path) => {
                // Convert RtlSdrDeviceConfig to DeviceSelector
                let config = &path.config;
                let device = if let Some(idx) = config.device {
                    // Device index specified
                    DeviceSelector::Index(idx)
                } else if config.serial.is_some()
                    || config.manufacturer.is_some()
                    || config.product.is_some()
                {
                    // At least one filter specified
                    DeviceSelector::Filter {
                        manufacturer: config.manufacturer.clone(),
                        product: config.product.clone(),
                        serial: config.serial.clone(),
                    }
                } else {
                    // Empty config, default to device 0
                    DeviceSelector::Index(0)
                };

                // Use gain from config or default to 49.6 for RTL-SDR
                let gain =
                    self.gain.clone().unwrap_or(Gain::Manual(RTLSDR_GAIN));

                // Use sample_rate from config or default to 2.4 MS/s
                let sample_rate = self.sample_rate.unwrap_or(RATE_2_4M);

                // Use bias_tee from config or default to false
                let bias_tee = self.bias_tee.unwrap_or(false);

                let config = DeviceConfig::RtlSdr(RtlSdrConfig {
                    device,
                    center_freq: MODES_FREQ as u32,
                    sample_rate: sample_rate as u32,
                    gain,
                    bias_tee,
                    freq_correction_ppm: 0,
                });
                tokio::spawn(supervise_sdr(
                    config,
                    tx,
                    serial,
                    sample_rate,
                    name,
                    shutdown_rx,
                    health,
                    source_label,
                ))
            }
            #[cfg(feature = "airspy")]
            Address::Airspy(path) => {
                let config = &path.config;
                let device = if let Some(idx) = config.device {
                    AirspyDeviceSelector::Index(idx)
                } else if let Some(ref serial) = config.serial {
                    match parse_airspy_serial(serial) {
                        Ok(value) => AirspyDeviceSelector::Serial(value),
                        Err(message) => {
                            eprintln!("WARNING: {message}. Defaulting to Airspy device 0.");
                            AirspyDeviceSelector::Index(0)
                        }
                    }
                } else {
                    AirspyDeviceSelector::Index(0)
                };

                // desperado maps 0-50 to the sensitivity presets of the Airspy (0-21):
                // the default is the maximum gain.
                let gain = self.gain.clone().unwrap_or(Gain::Manual(50.0));
                let sample_rate = self.sample_rate.unwrap_or(RATE_6M);
                let bias_tee = self.bias_tee.unwrap_or(false);
                let lna_gain = config.lna_gain;
                let mixer_gain = config.mixer_gain;
                let vga_gain = config.vga_gain;

                let config = DeviceConfig::Airspy(AirspyConfig {
                    device,
                    center_freq: MODES_FREQ as u32,
                    sample_rate: sample_rate as u32,
                    gain,
                    bias_tee,
                    packing: false,
                    lna_gain,
                    mixer_gain,
                    vga_gain,
                    gain_mode: AirspyGainMode::Sensitivity,
                });
                tokio::spawn(supervise_sdr(
                    config,
                    tx,
                    serial,
                    sample_rate,
                    name,
                    shutdown_rx,
                    health,
                    source_label,
                ))
            }
            #[cfg(feature = "hackrf")]
            Address::Hackrf(path) => {
                let config = &path.config;
                let device_idx = config.device.unwrap_or(0);
                // Default: amp enabled, freq offset -75 kHz (avoids DC spike at 1090 MHz)
                let amp_enable = config.amp_enable.unwrap_or(true);
                let lna_gain = config.lna_gain;
                let vga_gain = config.vga_gain;
                let freq_offset =
                    config.freq_offset_hz.unwrap_or(-75000) as i64;

                let gain = if lna_gain.is_some() || vga_gain.is_some() {
                    // Use element-based gains explicitly set in hackrf = { ... }
                    let mut elements = Vec::new();
                    if let Some(lna) = lna_gain {
                        elements.push(GainElement {
                            name: GainElementName::Lna,
                            value_db: lna as f64,
                        });
                    }
                    if let Some(vga) = vga_gain {
                        elements.push(GainElement {
                            name: GainElementName::Vga,
                            value_db: vga as f64,
                        });
                    }
                    Gain::Elements(elements)
                } else if let Some(g) = self.gain.clone() {
                    // Source-level linear gain override
                    g
                } else {
                    // Defaults: LNA=40 dB, VGA=55 dB (no external LNA, amp replaces it)
                    Gain::Elements(vec![
                        GainElement {
                            name: GainElementName::Lna,
                            value_db: 40.0,
                        },
                        GainElement {
                            name: GainElementName::Vga,
                            value_db: 55.0,
                        },
                    ])
                };
                let sample_rate = self.sample_rate.unwrap_or(RATE_6M);
                let bias_tee = self.bias_tee.unwrap_or(false);

                let config = DeviceConfig::HackRf(HackRfConfig {
                    device_index: device_idx,
                    center_freq: (MODES_FREQ as i64 + freq_offset) as u64,
                    sample_rate: sample_rate as u32,
                    gain,
                    amp_enable,
                    bias_tee,
                });
                tokio::spawn(supervise_sdr(
                    config,
                    tx,
                    serial,
                    sample_rate,
                    name,
                    shutdown_rx,
                    health,
                    source_label,
                ))
            }
            #[cfg(feature = "soapy")]
            Address::Soapy(soapy_path) => {
                let args = soapy_path.soapy.clone();

                // Use gain from config or default to 49.6 for SoapySDR (same as RTL-SDR)
                let gain = self.gain.clone().unwrap_or(Gain::Manual(49.6));
                let bias_tee = self.bias_tee.unwrap_or(false);

                // Use sample_rate from config or default to 2.4 MS/s
                let sample_rate = self.sample_rate.unwrap_or(RATE_2_4M);

                let config = DeviceConfig::Soapy(SoapyConfig {
                    args,
                    center_freq: MODES_FREQ,
                    sample_rate,
                    channel: 0,
                    gain,
                    bias_tee,
                });
                tokio::spawn(supervise_sdr(
                    config,
                    tx,
                    serial,
                    sample_rate,
                    name,
                    shutdown_rx,
                    health,
                    source_label,
                ))
            }
            #[cfg(feature = "sdr")]
            Address::File(file_path) => {
                let path = file_path.file.clone();
                let explicit_rate = self.sample_rate;
                let explicit_format = self.iq_format.clone();
                tokio::spawn(async move {
                    let replay = async {
                        use std::time::UNIX_EPOCH;
                        let expanded_path =
                            desperado::expanduser(path.as_str().into());
                        let parameters = iq_file_parameters(
                            &expanded_path,
                            explicit_rate,
                            explicit_format.as_deref(),
                        )?;
                        let file_time = match parameters.capture_start {
                            Some(start) => start,
                            None => {
                                warn!(source = source_label, "No complete UTC capture start in IQ filename; file modification/creation time is only an approximate replay origin");
                                let metadata = std::fs::metadata(
                                    &expanded_path,
                                )
                                .map_err(|e| {
                                    format!(
                                        "Failed to get IQ file metadata: {e}"
                                    )
                                })?;
                                metadata
                                    .modified()
                                    .or_else(|_| metadata.created())
                                    .map_err(|e| {
                                        format!(
                                            "No usable IQ file timestamp: {e}"
                                        )
                                    })?
                            }
                        };
                        let base_timestamp = file_time
                            .duration_since(UNIX_EPOCH)
                            .map_err(|e| {
                                format!(
                                    "IQ capture start precedes UNIX epoch: {e}"
                                )
                            })?
                            .as_secs_f64();
                        let chunk_size = 8136_u64;
                        let source = IqAsyncSource::from_file(
                            &expanded_path,
                            MODES_FREQ as u32,
                            parameters.sample_rate as u32,
                            chunk_size as usize,
                            parameters.format,
                        )
                        .await
                        .map_err(|e| format!("Failed to open IQ file: {e}"))?;
                        health::set_source_status(
                            &health,
                            &source_label,
                            SourceStatus::Healthy,
                        );
                        let stats_health = health.clone();
                        iqread::try_file_receiver_with_stats(
                            tx,
                            source,
                            serial,
                            parameters.sample_rate,
                            base_timestamp,
                            name,
                            move |stats| {
                                health::set_demod_stats(
                                    &stats_health,
                                    serial,
                                    stats,
                                )
                            },
                        )
                        .await
                        .map_err(|e| format!("IQ file read failed: {e}"))
                    };
                    let result = tokio::select! {
                        biased;
                        _ = shutdown_rx.recv() => Ok(()),
                        result = replay => result,
                    };
                    if let Err(error) = result {
                        let error = format!("{path:?}: {error}");
                        health::fail_input(
                            &health,
                            &source_label,
                            error.clone(),
                        );
                        error!(source = source_label, %error, "IQ file source failed");
                    }
                })
            }
            Address::Sero(sero) => {
                #[cfg(not(feature = "sero"))]
                {
                    let _ = sero;
                    health::set_source_status(
                        &health,
                        &source_label,
                        SourceStatus::Failed,
                    );
                    error!(source = source_label, "SeRo support is not enabled; compile jet1090 with the sero feature");
                    // Return a dummy task that completes immediately
                    tokio::spawn(async move {})
                }
                #[cfg(feature = "sero")]
                {
                    let client = sero::SeroClient::from(sero);
                    let connected_health = health.clone();
                    let connected_label = source_label.clone();
                    let output = tx.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            _ = shutdown_rx.recv() => {}
                            result = sero::receiver_with_connected_callback(client, tx, move || {
                                health::set_source_status(&connected_health, &connected_label, SourceStatus::Healthy);
                            }) => {
                                if !output.is_closed() {
                                    health::set_source_status(&health, &source_label, SourceStatus::Failed);
                                    match result {
                                        Err(error) => error!(source = source_label, error = %error, "SeRo receiver stopped"),
                                        Ok(()) => error!(source = source_label, "SeRo stream ended unexpectedly"),
                                    }
                                }
                            }
                        }
                    })
                }
            }
            _ => {
                let server_address = match &self.address {
                    Address::Tcp(address) => match address {
                        AddressPath::Short(s) => {
                            beast::BeastSource::Tcp(s.to_owned())
                        }
                        #[cfg(not(feature = "ssh"))]
                        AddressPath::Long(AddressStruct {
                            address,
                            port,
                            ..
                        }) => beast::BeastSource::Tcp(format!(
                            "{}:{}",
                            address, port
                        )),
                        #[cfg(feature = "ssh")]
                        AddressPath::Long(AddressStruct {
                            address,
                            port,
                            jump: None,
                        }) => {
                            beast::BeastSource::Tcp(format!("{address}:{port}"))
                        }
                        #[cfg(feature = "ssh")]
                        AddressPath::Long(AddressStruct {
                            address,
                            port,
                            jump: Some(jump),
                        }) => beast::BeastSource::TunnelledTcp(TunnelledTcp {
                            address: address.to_owned(),
                            port: *port,
                            jump: jump.to_owned(),
                        }),
                    },
                    Address::Udp(s) => beast::BeastSource::Udp(s.to_owned()),
                    Address::Websocket(address) => match address {
                        WebsocketPath::Short(s) => {
                            beast::BeastSource::Websocket(s.to_owned())
                        }
                        #[cfg(not(feature = "ssh"))]
                        WebsocketPath::Long(WebsocketStruct {
                            url, ..
                        }) => beast::BeastSource::Websocket(url.to_owned()),
                        #[cfg(feature = "ssh")]
                        WebsocketPath::Long(WebsocketStruct {
                            url,
                            jump: None,
                            ..
                        }) => beast::BeastSource::Websocket(url.to_owned()),
                        #[cfg(feature = "ssh")]
                        WebsocketPath::Long(WebsocketStruct {
                            url,
                            jump: Some(jump),
                        }) => {
                            let parsed_url = Url::parse(url).unwrap();
                            beast::BeastSource::TunnelledWebsocket(
                                TunnelledWebsocket {
                                    address: parsed_url
                                        .host_str()
                                        .unwrap()
                                        .to_owned(),
                                    port: parsed_url
                                        .port_or_known_default()
                                        .unwrap(),
                                    url: url.to_owned(),
                                    jump: jump.to_owned(),
                                },
                            )
                        }
                    },
                    _ => unreachable!(),
                };
                let source_health = health.clone();
                let status_health = health.clone();
                let status_label = source_label.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        result = beast::receiver_with_timing_callback(server_address, tx, serial, name, move |status| {
                            let status = match status {
                                beast::ConnectionStatus::Connecting => SourceStatus::Connecting,
                                beast::ConnectionStatus::Healthy => SourceStatus::Healthy,
                                beast::ConnectionStatus::Reconnecting => SourceStatus::Reconnecting,
                            };
                            health::set_source_status(&status_health, &status_label, status);
                        }, move |confirmed| {
                            clock_grids.lock().unwrap_or_else(|e| e.into_inner()).insert(serial, confirmed);
                        }) => {
                            if let Err(e) = result {
                                health::set_source_status(&source_health, &source_label, SourceStatus::Failed);
                                error!(source = source_label, error = %e, "Beast receiver stopped");
                            }
                        }
                        _ = shutdown_rx.recv() => {
                            // Silent shutdown
                        }
                    }
                })
            }
        }
    }
}

/// An intermediate structure defined so that you can keep your Sero entries in
/// your configuration file even if the sero feature is not activated
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct SeroParams {
    /// The access token
    pub token: String,
    /// Filter on DF messages to receive (default: all)
    pub df_filter: Option<Vec<u32>>,
    /// Filter on messages coming from a set of aircraft (default: all)
    pub aircraft_filter: Option<Vec<u32>>,
    /// Filter on sensor aliases (default: all)
    pub sensor_filter: Option<Vec<String>>,
    /// Jump to a different server (default: none)
    pub jump: Option<String>,
}

#[cfg(feature = "sero")]
impl From<&SeroParams> for sero::SeroClient {
    fn from(value: &SeroParams) -> Self {
        // TODO fallback to SERO_TOKEN environment variable
        // std::env::var("SERO_TOKEN")?
        sero::SeroClient {
            token: value.token.clone(),
            df_filter: value.df_filter.clone().unwrap_or_default(),
            aircraft_filter: value.aircraft_filter.clone().unwrap_or_default(),
            sensor_filter: value.sensor_filter.clone().unwrap_or_default(),
            jump: value.jump.clone(),
        }
    }
}
#[cfg(test)]
mod test {
    use super::*;

    #[cfg(feature = "sdr")]
    mod iq_files {
        use super::*;
        use desperado::IqFormat;
        use std::path::Path;
        use std::time::UNIX_EPOCH;

        #[test]
        fn gqrx_capture_metadata_including_compression_and_utc() {
            for suffix in ["raw", "raw.zst", "raw.ZST", "raw.zSt"] {
                let filename = format!(
                    "gqrx_20260603_083011_1090000000_6000000_fc.{suffix}"
                );
                let p = iq_file_parameters(Path::new(&filename), None, None)
                    .unwrap();
                assert_eq!(p.sample_rate, RATE_6M);
                assert_eq!(p.format, IqFormat::Cf32);
                assert_eq!(
                    p.capture_start
                        .unwrap()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs(),
                    1_780_475_411
                );
            }
        }

        #[test]
        fn explicit_parameters_override_filename_rate_and_format() {
            let p = iq_file_parameters(
                Path::new("gqrx_20260603_083011_1090000000_8000000_fc.raw"),
                Some(RATE_2_4M),
                Some("S16_LE"),
            )
            .unwrap();
            assert_eq!(p.sample_rate, RATE_2_4M);
            assert_eq!(p.format, IqFormat::Cs16);
            assert!(p.capture_start.is_some());
        }

        #[test]
        fn rtl_names_do_not_invent_a_capture_time() {
            for filename in [
                "rtlsdr_1090000000_6000000_cs16.iq",
                "rtlsdr_20260728_1090000000_6000000_cs16.iq.zst",
            ] {
                let p = iq_file_parameters(Path::new(filename), None, None)
                    .unwrap();
                assert_eq!(p.sample_rate, RATE_6M);
                assert_eq!(p.format, IqFormat::Cs16);
                assert!(p.capture_start.is_none());
            }
        }

        #[test]
        fn unknown_names_keep_legacy_defaults_and_accept_format_aliases() {
            let p = iq_file_parameters(Path::new("unknown.iq"), None, None)
                .unwrap();
            assert_eq!(p.sample_rate, RATE_2_4M);
            assert_eq!(p.format, IqFormat::Cu8);
            assert!(p.capture_start.is_none());
            for (value, expected) in [
                ("U8", IqFormat::Cu8),
                ("S16", IqFormat::Cs16),
                ("s16_le", IqFormat::Cs16),
                ("fc", IqFormat::Cf32),
                ("CF32", IqFormat::Cf32),
            ] {
                assert_eq!(
                    iq_file_parameters(
                        Path::new("unknown.iq"),
                        None,
                        Some(value)
                    )
                    .unwrap()
                    .format,
                    expected
                );
            }
        }

        #[test]
        fn invalid_parameters_and_wrong_center_are_rejected() {
            for rate in [0.0, -1.0, f64::NAN, f64::INFINITY, 8e6] {
                assert!(iq_file_parameters(
                    Path::new("unknown.iq"),
                    Some(rate),
                    None
                )
                .is_err());
            }
            assert!(iq_file_parameters(
                Path::new("unknown.iq"),
                None,
                Some("typo")
            )
            .is_err());
            assert!(iq_file_parameters(
                Path::new("rtlsdr_134000000_2400000_cu8.iq"),
                None,
                None
            )
            .unwrap_err()
            .contains("center frequency"));
            assert!(iq_file_parameters(
                Path::new("gqrx_20260603_083011_1090000000_8000000_fc.raw"),
                None,
                None
            )
            .unwrap_err()
            .contains("Unsupported IQ sample rate"));
        }

        #[test]
        fn wav_containers_are_not_treated_as_raw_iq() {
            for filename in [
                "SDRuno_20200908_152020Z_1090000kHz.wav",
                "capture.WAV",
                "capture.wav.zst",
                "capture.WAV.ZST",
                "capture.wav.zSt",
            ] {
                assert!(iq_file_parameters(
                    Path::new(filename),
                    Some(RATE_2_4M),
                    Some("cu8")
                )
                .unwrap_err()
                .contains("WAV"));
            }
        }

        #[tokio::test]
        async fn invalid_iq_source_fails_cleanly_without_opening_hardware() {
            let source: Source =
                toml::from_str("file = '/nonexistent.iq'\niq_format = 'typo'")
                    .unwrap();
            let label = source.health_label();
            let health = health::new_health();
            health::register_source(&health, label.clone());
            let (tx, _rx) = tokio::sync::mpsc::channel(1);
            let (_shutdown, shutdown_rx) = tokio::sync::broadcast::channel(1);
            source
                .receiver(
                    tx,
                    source.serial(),
                    None,
                    shutdown_rx,
                    health.clone(),
                    Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(
                health.lock().unwrap().sources[&label],
                SourceStatus::Failed
            );
        }
    }

    #[test]
    fn sero_health_labels_are_recognizable_and_do_not_change_sensor_ids() {
        let mut first: Source =
            toml::from_str("sero.token = 'first-private-token'").unwrap();
        let second: Source =
            toml::from_str("sero.token = 'second-private-token'").unwrap();
        assert!(first.health_label().starts_with("SeRo-"));
        assert!(!first.health_label().contains("first-private-token"));
        assert_ne!(first.health_label(), second.health_label());
        assert_eq!(first.serial(), 0);
        first.name = Some("Named subscription".to_string());
        assert_eq!(first.health_label(), "Named subscription");
    }

    #[cfg(not(feature = "sero"))]
    #[tokio::test]
    async fn disabled_sero_is_failed_and_does_not_log_credentials() {
        use tracing_subscriber::prelude::*;

        let source: Source =
            toml::from_str("sero.token = 'private-token-do-not-log'").unwrap();
        let label = source.health_label();
        let health = health::new_health();
        health::register_source(&health, label.clone());
        let subscriber = tracing_subscriber::registry()
            .with(health::UiEventLayer::new(health.clone()));
        let _guard = tracing::subscriber::set_default(subscriber);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let (_shutdown, shutdown_rx) = tokio::sync::broadcast::channel(1);
        source
            .receiver(
                tx,
                source.serial(),
                None,
                shutdown_rx,
                health.clone(),
                Default::default(),
            )
            .await
            .unwrap();
        let health = health.lock().unwrap();
        assert_eq!(health.sources[&label], SourceStatus::Failed);
        assert_eq!(health.events.len(), 1);
        assert_eq!(health.events[0].source, label);
        assert!(!health.events[0]
            .message
            .contains("private-token-do-not-log"));
    }

    #[test]
    fn test_source() {
        #[cfg(feature = "rtlsdr")]
        {
            let source = Source::from_str("rtlsdr:");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                assert!(matches!(address, Address::Rtlsdr(_)));
            }

            let source = Source::from_str("rtlsdr://serial=00000001");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                assert!(matches!(address, Address::Rtlsdr(_)));
            }

            let source = Source::from_str("rtlsdr:@LFBO");
            assert!(source.is_ok());
            if let Ok(Source {
                address,
                name,
                latitude,
                longitude,
                ..
            }) = source
            {
                assert!(matches!(address, Address::Rtlsdr(_)));
                assert_eq!(name, None);
                assert_eq!(latitude, Some(43.628101));
                assert_eq!(longitude, Some(1.367263));
            }
        }

        #[cfg(feature = "airspy")]
        {
            let source = Source::from_str("airspy:");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                assert!(matches!(address, Address::Airspy(_)));
            }

            let source = Source::from_str("airspy://1");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                if let Address::Airspy(path) = address {
                    assert_eq!(path.config.device, Some(1));
                    assert_eq!(path.config.serial, None);
                } else {
                    unreachable!();
                }
            }

            let source =
                Source::from_str("airspy://serial=0x35AC63DC2D8C7A4F?LFBO");
            assert!(source.is_ok());
            if let Ok(Source {
                address,
                latitude,
                longitude,
                ..
            }) = source
            {
                if let Address::Airspy(path) = address {
                    assert_eq!(
                        path.config.serial,
                        Some("0x35AC63DC2D8C7A4F".to_string())
                    );
                    assert_eq!(path.config.device, None);
                } else {
                    unreachable!();
                }
                assert_eq!(latitude, Some(43.628101));
                assert_eq!(longitude, Some(1.367263));
            }
        }

        #[cfg(feature = "hackrf")]
        {
            let source = Source::from_str("hackrf:");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                assert!(matches!(address, Address::Hackrf(_)));
            }

            let source = Source::from_str("hackrf://1");
            assert!(source.is_ok());
            if let Ok(Source { address, .. }) = source {
                if let Address::Hackrf(path) = address {
                    assert_eq!(path.config.device, Some(1));
                } else {
                    unreachable!();
                }
            }

            let source = Source::from_str("hackrf://?LFBO");
            assert!(source.is_ok());
            if let Ok(Source {
                address,
                latitude,
                longitude,
                ..
            }) = source
            {
                assert!(matches!(address, Address::Hackrf(_)));
                assert_eq!(latitude, Some(43.628101));
                assert_eq!(longitude, Some(1.367263));
            }
        }

        let source = Source::from_str("http://default");
        assert!(source.is_err());

        let source = Source::from_str(":4003");
        assert!(source.is_ok());
        if let Ok(Source {
            address: Address::Tcp(path),
            name,
            latitude,
            longitude,
            ..
        }) = source
        {
            assert_eq!(path, AddressPath::Short("0.0.0.0:4003".to_string()));
            assert_eq!(name, None);
            assert_eq!(latitude, None);
            assert_eq!(longitude, None);
        }

        let source = Source::from_str(":4003?LFBO");
        assert!(source.is_ok());
        if let Ok(Source {
            address: Address::Tcp(path),
            name,
            latitude,
            longitude,
            ..
        }) = source
        {
            assert_eq!(path, AddressPath::Short("0.0.0.0:4003".to_string()));
            assert_eq!(name, None);
            assert_eq!(latitude, Some(43.628101));
            assert_eq!(longitude, Some(1.367263));
        }

        let source = Source::from_str("ws://1.2.3.4:4003/get?LFBO");
        assert!(source.is_ok());
        if let Ok(Source {
            address,
            name,
            latitude,
            longitude,
            ..
        }) = source
        {
            assert_eq!(
                address,
                Address::Websocket(WebsocketPath::Short(
                    "ws://1.2.3.4:4003/get".to_string()
                ))
            );
            assert_eq!(name, None);
            assert_eq!(latitude, Some(43.628101));
            assert_eq!(longitude, Some(1.367263));
        }
    }

    #[test]
    fn test_toml_deserialization() {
        // Test RTL-SDR deserialization - structured format with device index
        #[cfg(feature = "rtlsdr")]
        {
            let toml = r#"
                rtlsdr = { device = 0 }
                latitude = 43.5993189
                longitude = 1.4362472
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse structured TOML with device");
            assert!(matches!(source.address, Address::Rtlsdr(_)));
            if let Address::Rtlsdr(path) = &source.address {
                assert_eq!(path.config.device, Some(0));
                assert_eq!(path.config.serial, None);
            } else {
                panic!("Expected Address::Rtlsdr");
            }

            // Test RTL-SDR deserialization - structured format with serial
            let toml = r#"
                rtlsdr = { serial = "00000001" }
                latitude = 43.5993189
                longitude = 1.4362472
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse structured TOML with serial");
            assert!(matches!(source.address, Address::Rtlsdr(_)));
            if let Address::Rtlsdr(path) = &source.address {
                assert_eq!(path.config.device, None);
                assert_eq!(path.config.serial, Some("00000001".to_string()));
            } else {
                panic!("Expected Address::Rtlsdr");
            }

            // Test RTL-SDR deserialization - structured format with all filters
            let toml = r#"
                rtlsdr = { serial = "00000001", manufacturer = "Realtek", product = "RTL2838UHIDIR" }
                latitude = 43.5993189
                longitude = 1.4362472
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse structured TOML with filters");
            assert!(matches!(source.address, Address::Rtlsdr(_)));
            if let Address::Rtlsdr(path) = &source.address {
                assert_eq!(path.config.device, None);
                assert_eq!(path.config.serial, Some("00000001".to_string()));
                assert_eq!(
                    path.config.manufacturer,
                    Some("Realtek".to_string())
                );
                assert_eq!(
                    path.config.product,
                    Some("RTL2838UHIDIR".to_string())
                );
            } else {
                panic!("Expected Address::Rtlsdr");
            }
        }

        #[cfg(feature = "airspy")]
        {
            let toml = r#"
                airspy = { device = 0 }
                latitude = 43.5993189
                longitude = 1.4362472
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse Airspy TOML with device");
            assert!(matches!(source.address, Address::Airspy(_)));
            if let Address::Airspy(path) = &source.address {
                assert_eq!(path.config.device, Some(0));
                assert_eq!(path.config.serial, None);
            }

            let toml = r#"
                airspy = { serial = "0x35AC63DC2D8C7A4F" }
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse Airspy TOML with serial");
            assert!(matches!(source.address, Address::Airspy(_)));
            if let Address::Airspy(path) = &source.address {
                assert_eq!(path.config.device, None);
                assert_eq!(
                    path.config.serial,
                    Some("0x35AC63DC2D8C7A4F".to_string())
                );
            }
        }

        #[cfg(feature = "hackrf")]
        {
            let toml = r#"
                hackrf = { device = 0 }
                latitude = 43.5993189
                longitude = 1.4362472
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse HackRF TOML with device");
            assert!(matches!(source.address, Address::Hackrf(_)));
            if let Address::Hackrf(path) = &source.address {
                assert_eq!(path.config.device, Some(0));
            }

            let toml = r#"
                hackrf = { device = 1 }
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse HackRF TOML with device 1");
            assert!(matches!(source.address, Address::Hackrf(_)));
            if let Address::Hackrf(path) = &source.address {
                assert_eq!(path.config.device, Some(1));
            }
        }

        // Test SoapySDR deserialization
        #[cfg(feature = "soapy")]
        {
            let toml = r#"
                soapy = "driver=rtlsdr"
            "#;
            let source: Source =
                toml::from_str(toml).expect("Failed to parse TOML");
            assert!(matches!(source.address, Address::Soapy(_)));
            if let Address::Soapy(path) = &source.address {
                assert_eq!(path.soapy, "driver=rtlsdr");
            }
        }

        // Test TCP deserialization (should work regardless of features)
        let toml = r#"
            tcp = "localhost:10003"
            name = "local-beast"
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse TOML");
        assert!(matches!(source.address, Address::Tcp(_)));
        assert_eq!(source.name, Some("local-beast".to_string()));
    }

    #[test]
    fn test_invalid_keys_rejected() {
        // Test that typos in field names are rejected (e.g., "gaoain" instead of "gain")
        #[cfg(feature = "sdr")]
        {
            let toml = r#"
                tcp = "localhost:10003"
                gaoain = 39
            "#;
            let result: Result<Source, _> = toml::from_str(toml);
            assert!(
                result.is_err(),
                "Expected error for typo 'gaoain', but parsing succeeded: {:?}",
                result
            );
            if let Err(e) = result {
                let error_msg = e.to_string();
                assert!(
                    error_msg.contains("unknown field")
                        || error_msg.contains("gaoain"),
                    "Error should mention unknown field, got: {}",
                    error_msg
                );
            }
        }

        // Test that invalid keys in the RTL-SDR device config are rejected
        #[cfg(feature = "rtlsdr")]
        {
            let toml = r#"
                rtlsdr = { device = 0, invalid_param = "bad" }
            "#;
            let result: Result<Source, _> = toml::from_str(toml);
            assert!(
                result.is_err(),
                "Expected error for invalid RTL-SDR field, but got: {:?}",
                result
            );
        }
    }

    #[test]
    #[cfg(feature = "rtlsdr")]
    fn test_gain_configuration() {
        // Test default gain (should be None in the struct, 49.6 will be used at runtime)
        let toml = r#"
            rtlsdr = { device = 0 }
            latitude = 43.5993189
            longitude = 1.4362472
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse TOML");
        assert_eq!(source.gain, None);

        // Test explicit gain configuration
        let toml = r#"
            rtlsdr = { device = 0 }
            latitude = 43.5993189
            longitude = 1.4362472
            gain = 42.5
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse TOML with gain");
        assert_eq!(source.gain, Some(Gain::Manual(42.5)));

        // Test gain with serial number selection
        let toml = r#"
            rtlsdr = { serial = "00000001" }
            gain = 30.0
        "#;
        let source: Source = toml::from_str(toml)
            .expect("Failed to parse TOML with serial and gain");
        if let Address::Rtlsdr(path) = &source.address {
            assert_eq!(path.config.serial, Some("00000001".to_string()));
        }
        assert_eq!(source.gain, Some(Gain::Manual(30.0)));
    }

    #[test]
    fn test_mutually_exclusive_position_fields() {
        // Test that airport and latitude/longitude cannot be specified together
        let toml = r#"
            tcp = "localhost:10003"
            airport = "LFBO"
            latitude = 43.628101
            longitude = 1.367263
        "#;
        let result: Result<Source, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "Expected error when both airport and coordinates are specified: {:?}",
            result
        );
        if let Err(e) = result {
            let error_msg = e.to_string();
            assert!(
                error_msg.contains("airport")
                    || error_msg.contains("latitude")
                    || error_msg.contains("both"),
                "Error should mention conflicting fields, got: {}",
                error_msg
            );
        }

        // Test that latitude without longitude is rejected
        let toml = r#"
            tcp = "localhost:10003"
            latitude = 43.628101
        "#;
        let result: Result<Source, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "Expected error when only latitude is specified: {:?}",
            result
        );
        if let Err(e) = result {
            let error_msg = e.to_string();
            assert!(
                error_msg.contains("latitude")
                    && error_msg.contains("longitude"),
                "Error should mention both latitude and longitude, got: {}",
                error_msg
            );
        }

        // Test that longitude without latitude is rejected
        let toml = r#"
            tcp = "localhost:10003"
            longitude = 1.367263
        "#;
        let result: Result<Source, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "Expected error when only longitude is specified: {:?}",
            result
        );

        // Test that airport alone is valid
        let toml = r#"
            tcp = "localhost:10003"
            airport = "LFBO"
        "#;
        let result: Result<Source, _> = toml::from_str(toml);
        assert!(
            result.is_ok(),
            "Airport alone should be valid: {:?}",
            result
        );

        // Test that latitude+longitude together is valid
        let toml = r#"
            tcp = "localhost:10003"
            latitude = 43.628101
            longitude = 1.367263
        "#;
        let result: Result<Source, _> = toml::from_str(toml);
        assert!(
            result.is_ok(),
            "Latitude+longitude together should be valid: {:?}",
            result
        );
    }

    #[test]
    #[cfg(feature = "sdr")]
    fn test_gain_in_uri() {
        // Test gain parameter in URI
        let source = Source::from_str("rtlsdr://0?gain=40");
        assert!(
            source.is_ok(),
            "Failed to parse URI with gain: {:?}",
            source
        );
        if let Ok(src) = source {
            assert_eq!(src.gain, Some(Gain::Manual(40.0)));
        }

        // Test gain with airport code (using ? syntax)
        let source = Source::from_str("rtlsdr://0?LFBO&gain=42.5");
        assert!(
            source.is_ok(),
            "Failed to parse URI with airport and gain: {:?}",
            source
        );
        if let Ok(src) = source {
            assert_eq!(src.gain, Some(Gain::Manual(42.5)));
            assert_eq!(src.latitude, Some(43.628101));
            assert_eq!(src.longitude, Some(1.367263));
        }

        // Test gain with airport code (using @ syntax for retro-compatibility)
        let source = Source::from_str("rtlsdr://0@LFBO&gain=42.5");
        assert!(
            source.is_ok(),
            "Failed to parse URI with @ and gain: {:?}",
            source
        );
        if let Ok(src) = source {
            assert_eq!(src.gain, Some(Gain::Manual(42.5)));
            assert_eq!(src.latitude, Some(43.628101));
            assert_eq!(src.longitude, Some(1.367263));
        }

        // Test gain before airport code
        let source = Source::from_str("rtlsdr://0?gain=35&LFBO");
        assert!(
            source.is_ok(),
            "Failed to parse URI with gain before airport: {:?}",
            source
        );
        if let Ok(src) = source {
            assert_eq!(src.gain, Some(Gain::Manual(35.0)));
            assert_eq!(src.latitude, Some(43.628101));
            assert_eq!(src.longitude, Some(1.367263));
        }

        // Test TCP with gain
        let source = Source::from_str("tcp://localhost:10003?gain=30");
        assert!(
            source.is_ok(),
            "Failed to parse TCP URI with gain: {:?}",
            source
        );
        if let Ok(src) = source {
            assert_eq!(src.gain, Some(Gain::Manual(30.0)));
        }

        // Test that invalid gain value is ignored (non-numeric)
        let source = Source::from_str("rtlsdr://0?gain=invalid");
        assert!(source.is_ok(), "Should parse URI even with invalid gain");
        if let Ok(src) = source {
            assert_eq!(src.gain, None); // Invalid gain should be ignored
        }
    }

    #[test]
    #[cfg(feature = "sdr")]
    fn test_file_source_url_parsing() {
        // Test absolute path
        let source = Source::from_str("file:///home/user/adsb.iq");
        assert!(
            source.is_ok(),
            "Failed to parse file:// with absolute path: {:?}",
            source.err()
        );
        if let Ok(Source { address, .. }) = source {
            match address {
                Address::File(path) => {
                    assert_eq!(path.file, "/home/user/adsb.iq");
                }
                _ => panic!("Expected Address::File, got {:?}", address),
            }
        }

        // Test path with tilde
        let source = Source::from_str("file://~/recordings/adsb.iq");
        assert!(
            source.is_ok(),
            "Failed to parse file:// with tilde: {:?}",
            source.err()
        );
        if let Ok(Source { address, .. }) = source {
            match address {
                Address::File(path) => {
                    assert_eq!(path.file, "~/recordings/adsb.iq");
                }
                _ => panic!("Expected Address::File, got {:?}", address),
            }
        }

        // Test with format parameter
        let source = Source::from_str("file:///home/user/adsb.iq?format=cu8");
        assert!(
            source.is_ok(),
            "Failed to parse file:// with format parameter: {:?}",
            source.err()
        );
        if let Ok(Source {
            address, iq_format, ..
        }) = source
        {
            match address {
                Address::File(path) => {
                    assert_eq!(path.file, "/home/user/adsb.iq");
                }
                _ => panic!("Expected Address::File, got {:?}", address),
            }
            assert_eq!(iq_format, Some("cu8".to_string()));
        }

        // Test with cs8 format
        let source = Source::from_str("file://~/test.iq?format=cs8");
        assert!(source.is_ok(), "Failed to parse file:// with cs8 format");
        if let Ok(Source { iq_format, .. }) = source {
            assert_eq!(iq_format, Some("cs8".to_string()));
        }

        // Test with cs16 format
        let source = Source::from_str("file:///data/recording.iq?format=cs16");
        assert!(source.is_ok(), "Failed to parse file:// with cs16 format");
        if let Ok(Source { iq_format, .. }) = source {
            assert_eq!(iq_format, Some("cs16".to_string()));
        }

        // Test with format and airport
        let source =
            Source::from_str("file:///home/user/adsb.iq?format=cu8&LFBO");
        assert!(
            source.is_ok(),
            "Failed to parse file:// with format and airport: {:?}",
            source.err()
        );
        if let Ok(Source {
            address,
            iq_format,
            latitude,
            longitude,
            ..
        }) = source
        {
            match address {
                Address::File(path) => {
                    assert_eq!(path.file, "/home/user/adsb.iq");
                }
                _ => panic!("Expected Address::File, got {:?}", address),
            }
            assert_eq!(iq_format, Some("cu8".to_string()));
            assert_eq!(latitude, Some(43.628101));
            assert_eq!(longitude, Some(1.367263));
        }

        // Test without format parameter (should default to None, then cu8 at runtime)
        let source = Source::from_str("file:///path/to/file.iq");
        assert!(source.is_ok(), "Failed to parse file:// without format");
        if let Ok(Source { iq_format, .. }) = source {
            assert_eq!(iq_format, None);
        }
    }

    #[test]
    #[cfg(feature = "sdr")]
    fn test_file_source_toml_deserialization() {
        // Test basic file source
        let toml = r#"
            file = "/home/user/adsb.iq"
            iq_format = "cu8"
            name = "Test Recording"
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse file TOML");
        match source.address {
            Address::File(path) => {
                assert_eq!(path.file, "/home/user/adsb.iq");
            }
            _ => panic!("Expected Address::File"),
        }
        assert_eq!(source.iq_format, Some("cu8".to_string()));
        assert_eq!(source.name, Some("Test Recording".to_string()));

        // Test file source with tilde
        let toml = r#"
            file = "~/recordings/flight.iq"
            iq_format = "cs8"
            airport = "LFBO"
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse file TOML with tilde");
        match source.address {
            Address::File(path) => {
                assert_eq!(path.file, "~/recordings/flight.iq");
            }
            _ => panic!("Expected Address::File"),
        }
        assert_eq!(source.iq_format, Some("cs8".to_string()));
        assert_eq!(source.airport, Some("LFBO".to_string()));

        // Test file source with cs16 format
        let toml = r#"
            file = "/data/recording.iq"
            iq_format = "cs16"
            latitude = 43.5993189
            longitude = 1.4362472
        "#;
        let source: Source =
            toml::from_str(toml).expect("Failed to parse file TOML with cs16");
        match source.address {
            Address::File(path) => {
                assert_eq!(path.file, "/data/recording.iq");
            }
            _ => panic!("Expected Address::File"),
        }
        assert_eq!(source.iq_format, Some("cs16".to_string()));
        assert_eq!(source.latitude, Some(43.5993189));
        assert_eq!(source.longitude, Some(1.4362472));

        // Test file source without iq_format (optional field)
        let toml = r#"
            file = "/path/to/file.iq"
            name = "Default Format"
        "#;
        let source: Source = toml::from_str(toml)
            .expect("Failed to parse file TOML without format");
        match source.address {
            Address::File(path) => {
                assert_eq!(path.file, "/path/to/file.iq");
            }
            _ => panic!("Expected Address::File"),
        }
        assert_eq!(source.iq_format, None); // Should default to cu8 at runtime
        assert_eq!(source.name, Some("Default Format".to_string()));
    }

    #[test]
    #[cfg(any(feature = "rtlsdr", feature = "soapy"))]
    fn test_bias_tee_configuration() {
        // Test bias_tee in TOML for RTL-SDR
        #[cfg(feature = "rtlsdr")]
        {
            let toml = r#"
                rtlsdr = { device = 0 }
                bias_tee = true
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse TOML with bias_tee");
            assert_eq!(source.bias_tee, Some(true));

            // Test default (no bias_tee specified)
            let toml = r#"
                rtlsdr = { device = 0 }
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse TOML without bias_tee");
            assert_eq!(source.bias_tee, None);

            // Test bias_tee = false
            let toml = r#"
                rtlsdr = { device = 0 }
                bias_tee = false
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse TOML with bias_tee=false");
            assert_eq!(source.bias_tee, Some(false));

            // Test bias_tee in URI - various formats
            let test_cases = vec![
                ("rtlsdr://0?bias_tee=true", Some(true)),
                ("rtlsdr://0?bias_tee=1", Some(true)),
                ("rtlsdr://0?bias_tee=yes", Some(true)),
                ("rtlsdr://0?bias_tee=on", Some(true)),
                ("rtlsdr://0?bias_tee=false", Some(false)),
                ("rtlsdr://0?bias_tee=0", Some(false)),
                ("rtlsdr://0?bias_tee=no", Some(false)),
                ("rtlsdr://0?bias_tee=off", Some(false)),
                ("rtlsdr://0?bias_tee=invalid", None), // Invalid value ignored
                ("rtlsdr://0", None),                  // No bias_tee specified
            ];

            for (uri, expected) in test_cases {
                let source = Source::from_str(uri);
                assert!(source.is_ok(), "Failed to parse URI: {}", uri);
                if let Ok(src) = source {
                    assert_eq!(
                        src.bias_tee, expected,
                        "Failed for URI: {}",
                        uri
                    );
                }
            }

            // Test combined with gain and airport
            let source =
                Source::from_str("rtlsdr://0?LFBO&gain=42.5&bias_tee=true");
            assert!(source.is_ok(), "Failed to parse URI with all parameters");
            if let Ok(src) = source {
                assert_eq!(src.bias_tee, Some(true));
                assert_eq!(src.gain, Some(Gain::Manual(42.5)));
                assert_eq!(src.latitude, Some(43.628101));
                assert_eq!(src.longitude, Some(1.367263));
            }
        }

        // Test bias_tee in TOML for SoapySDR
        #[cfg(feature = "soapy")]
        {
            let toml = r#"
                soapy = "driver=rtlsdr"
                bias_tee = true
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse Soapy TOML with bias_tee");
            assert_eq!(source.bias_tee, Some(true));

            // Test default (no bias_tee specified)
            let toml = r#"
                soapy = "driver=rtlsdr"
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse Soapy TOML without bias_tee");
            assert_eq!(source.bias_tee, None);

            // Test bias_tee = false
            let toml = r#"
                soapy = "driver=rtlsdr"
                bias_tee = false
            "#;
            let source: Source = toml::from_str(toml)
                .expect("Failed to parse Soapy TOML with bias_tee=false");
            assert_eq!(source.bias_tee, Some(false));
        }
    }
}
