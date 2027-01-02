# Changelog

## [Unreleased]

### Faster decoding

- Decode Mode S messages about 30 times faster, with almost no memory
  allocation. Most of the gain comes from reading bit fields in big-endian
  order. See [#592](https://github.com/xoolive/jet1090/pull/592) for details.

### Comm-B decoding

- Fix the value of `dte` in BDS 1,0, and of `reserved_data` in BDS 0,9: their
  bytes were swapped.
- In DF 20, only infer BDS 0,5 when both altitudes are available and equal. Two
  missing altitudes were considered as equal. Type code 22 is now accepted.
- In Rust, `infer_bds` returns no candidate for payloads shorter than 7 bytes.

## [0.10.0] - 2027-01-01

### Upgrade notes

- With SDR receivers, the `frame` of short messages (DF 0, 4, 5, 11) is now 7
  bytes long instead of 14.
- With an Airspy, all levels in dBFS rise by 6 dB. The SNR is unchanged.

### Parquet output

- Add `--output-parquet` to write messages in a directory of Parquet files. A
  new file starts every minute (`--parquet-interval`), and files are merged
  every hour.
- Convert captures to Parquet with `decode1090 file` when the output filename
  ends in `.parquet`.

### Position speed check

- Resume airborne positions within a few messages after a receiver stall. A
  message received before the interruption but timestamped after it made the
  next positions look too fast, and they were rejected for up to 2 minutes.
  The fourth consecutive rejected position consistent with the previous ones
  is now accepted, within 50 km of the last accepted position. Further
  positions remain rejected, as they may come from GPS spoofing.

### SDR receivers

- Decode more messages at 6 MS/s (Airspy, HackRF, etc.): 40 to 95% more on
  recordings. The difference is larger with live receivers, especially at a low
  gain, where few messages or none were decoded. Pulses are now compared with
  the gaps next to them, not with a noise level estimated from a fixed value.
- Merge short messages (DF 0, 4, 5, 11) received by several SDR receivers. Their
  frames ended with 7 meaningless bytes, and were considered as different. These
  bytes are also removed from all outputs.
- After at least 30 seconds of reception, wait for 1 second again before the
  first attempt to reconnect. The delay used to stay at the value reached after
  previous failures (up to 30 seconds).
- Fix the documentation of the Airspy gain: the default value (50) is the
  maximum, not a middle point.
- Update `desperado` to 0.7.0. The samples of an Airspy were at half scale: all
  its levels in dBFS (`rssi`, `noise_floor`, etc.) rise by 6 dB, the SNR is
  unchanged, and more messages are decoded when the gain is low. Clipped samples
  and strong signals were hardly ever counted.
- The bias tee of RTL-SDR and Airspy is turned off when jet1090 stops. It used to
  stay on.

### rs1090 in Rust

- In Rust, the deduplication of jet1090 is available to other applications in
  the new `rs1090::dedup` module. The behavior of jet1090 is unchanged.
- Remove dead code warnings when rs1090 is compiled without the `sdr` feature,
  and only depend on `tonic-prost-build` with the `sero` feature.
- In Rust, add `Message::icao24()` and the `rs1090::parquet` module (`parquet`
  feature).

## [0.9.0] - 2026-12-14

### Upgrade notes

- BDS 0,8 JSON now emits `category` instead of `wake_vortex`. Existing JSON
  with `wake_vortex` can still be read.
- Python now requires 3.12 or newer. To retain the previous Comm-B decoding
  behavior for timestamped sequences, pass `sanitize_commb=False`.
- Rust callers should migrate from `decode_positions` to `decode_offline`
  and handle missing BDS 0,9 ground velocity fields as `None`.

### ADS-B airborne velocity (BDS 0,9)

- Report a GNSS/barometric altitude difference of 0 ft when encoded, rather
  than treating it as unavailable.
- Omit ground speed and track when either horizontal component is unavailable,
  and use the 4 kt resolution for subtype 2
  ([#574](https://github.com/xoolive/jet1090/issues/574)).
- In Rust, the two ground velocity components, `groundspeed`, and `track` in
  `GroundSpeedDecoding` are now `Option<f64>`.

### Python Comm-B decoding

- Apply the contextual Comm-B checks used by `decode1090` by default in
  `rs1090.decode()` for timestamped sequences. Pass `sanitize_commb=False`
  for the previous behavior. Untimed decoding is unchanged.
- In Rust, replace `decode_positions` with `decode_offline`, which takes a
  `sanitize_commb` flag in addition to the CPR settings.

### Signal level (`rssi`) of SDR sources

- At 6 MS/s, compute the signal level from the raw sample power instead of
  the filtered energy (3-sample window, DC removal), which read about 2.8 dB
  too low. Both demodulators now report the mean power over the message bits,
  in dBFS: on the same capture, resampled to 2.4 MS/s, levels agree within
  0.35 dB (the remaining difference is the noise in the wider band).
- At 2.4 MS/s, average the power over the whole message as readsb does
  (2.4 samples per bit), instead of over its first 33 samples only: levels
  change by 0.2 dB on average.

### Receiver statistics

- SDR and IQ file sources report receiver statistics for every second of
  signal, in a new `demod` field of `/sensors`: noise floor (median sample
  power), clipped samples, signal level percentiles and median SNR of accepted
  messages, strong signals (above -3 dBFS), demodulator funnel (preambles
  detected, preambles retained after the signal-to-noise and pulse checks,
  messages accepted), message rate, demodulation CPU load and, for live
  receivers, an estimate of missing samples.
- Windows are counted in samples, not in wall-clock time, so that IQ file
  replays report the same figures as live receivers.
- Messages from SDR and IQ file sources have a new `snr` field in their
  metadata: the signal level above the noise floor of the last second, in
  dB. It is absent during the first second of signal.
- With a Redis output, statistics are also published once per second and per
  sensor on a second topic, the message topic followed by `:sensors`
  (`jet1090:sensors` by default), as `{"serial", "name", "demod"}` objects.
- In Rust, `iqread::receiver_with_stats()` and
  `iqread::try_file_receiver_with_stats()` take a callback receiving each
  `DemodStats`; `demodulate2400_counted()` and `demodulate6000_counted()`
  count preambles into `DemodCounters`.

### Position speed check

- Accept airborne positions faster than 1200 km/h when the aircraft's own
  ground speed (BDS 0,9, less than 5 minutes old) is higher: with a strong
  tailwind, airliners fly at 650 to 680 kt over ground, and all their
  positions were rejected. The threshold becomes 1.2 times that speed.
- Allow 100 m on top of the speed check, for timestamp jitter and CPR
  rounding: between positions 0.5 s apart, the apparent speed varies by
  about ±25%.

### Emitter category

- Fix the surface category set (TC=2) of aircraft identification messages
  (BDS 0,8), shifted by one: CA=2 is a surface service vehicle and CA=3 a
  point obstacle (DO-260B Table 2-17), not the reverse. CA=4 and CA=5 are now
  decoded as cluster and line obstacles, CA=6 and CA=7 as reserved.
- The `"Obstruction"` value is replaced by `"Point obstacle"`,
  `"Cluster obstacle"` and `"Line obstacle"`.
- Rename the `wake_vortex` field of BDS 0,8 messages to `category`: it is the
  ADS-B emitter category (DO-260B §2.2.3.2.5.2), which also covers gliders,
  drones, surface vehicles and obstacles. `wake_vortex` is still accepted when
  deserializing older JSON. In Rust, `WakeVortex` becomes `EmitterCategory`
  (the old name remains as a deprecated alias) and `wake_vortex()` becomes
  `emitter_category()`. The `wake_vortex` hazard of BDS 4,5 is unchanged.

### Vertical rate source

- Fix the vertical rate source of airborne velocity messages (BDS 0,9), which
  was inverted: ME bit 36 is 0 for a geometric source (GNSS or INS) and 1 for
  a barometric source (DO-260B Table 2-27, ICAO Doc 9871 Table A-2-9a).
  `vrate_src` values decoded by earlier versions are swapped.

### DF18 (TIS-B, ADS-R) decoding

- Decode the ICAO/Mode A flag (IMF) of fine TIS-B (CF=2, CF=5) and ADS-R
  (CF=6) messages into a new `imf` field, at the bit each message type
  redefines (DO-260B §2.2.17.3, §2.2.18.4). Airborne positions no longer
  report that bit as `NICb`.
- Decode the NACp and NACv of TIS-B velocity messages from their own bits;
  the geometric height difference is only reported when the GEO flag is set.
- Decode coarse TIS-B airborne positions (CF=3): service volume ID,
  altitude, ground track and speed, and 12-bit CPR positions. Reject TIS-B/ADS-R
  management (CF=4) and reserved (CF=7) messages instead of decoding them as
  DF17 payloads.
- Reject DF18 messages with an invalid CRC, as for DF17: their PI field is
  the parity with an interrogator identifier of 0. The demodulator already
  required it; the decoder accepted corrupted DF18 frames from other sources.
- Keep the CPR state of DF18 positions apart from the DF17 state of the same
  address. Relayed positions (e.g. multilateration results re-encoded by
  feeders, seconds late) no longer break DF17 even/odd pairs nor get rejected
  by the speed check.

### Dependencies

- Bump deku to 0.21, desperado to 0.6, dirs to 7, reqwest to 0.13,
  rusqlite to 0.43, ssh2-config to 0.10, zip to 9, zstd to 0.14 and approx to
  0.7, and update `Cargo.lock`, `python/uv.lock` and the WebAssembly test
  dependencies (jest 30).
- With reqwest 0.13, rustls uses aws-lc-rs instead of ring.
- With ssh2-config 0.10, an invalid value in `~/.ssh/config` fails parsing.
- Python: the minimum version is now 3.12, and `typing_extensions` is no
  longer a dependency.
- Python: invalid argument types of `rs1090.flarm()` raise `TypeError`
  instead of `ValueError`. The stubs of the Rust functions return the pickled
  `list[int]` they actually return.

## [0.8.1] - 2026-11-10

### Release scope

- This patch includes the DF11 JSON schema adjustment described below, finite
  IQ replay completion/error reporting and offline demodulator continuity.
- Desperado remains locked to 0.5.2. Automatic inference of timestamped
  receiver-prefixed RTL-SDR/Airspy names from upstream Desperado #70 is not
  included; it requires a later Desperado release and dependency update.
- Live IQ timestamp-origin interpretation and adoption of continuous live
  demodulator state remain separate work. No GPS timing correction is claimed.

### IQ replay chunk continuity

- Keep the 2.4 MS/s unscanned lookahead and the 6 MS/s filter, detector and
  scan state across file buffers. Derive replay timestamps from absolute
  64-bit sample indices instead of buffer-local positions.
- Scan adjacent sample phases after a failed 6 MS/s candidate rather than
  skipping a full bit and potentially missing the real preamble. Detector
  thresholds, CRC/DF validation and successful-frame skips are unchanged.
  This search correction applies to one-shot/live demodulation too; live
  timestamp-origin interpretation is not changed.
- Flush only complete candidates supported by received samples at EOF/read
  failure, without padding; preserve public replay and one-shot signatures.
- Add chunk/phase/tail/counter regressions and opt-in private-recording
  validation with independently corroborated real-frame anchors. No raw
  recordings are bundled or downloaded.

### Finite IQ replay completion

- Let plain headless runs reach EOF after all sources finish, drain decoding
  and deduplication, and finalize outputs. Keep interactive/web sessions open
  until explicitly stopped.
- Report IQ file setup/read failures through source health and a nonzero exit,
  independently of log filtering, without discarding already accepted messages
  or stopping healthy concurrent inputs early. Treat EOF and cancellation as
  successful completion.
- Honor the CLI `--no-deduplication` flag instead of silently retaining the
  default/configured deduplication mode.
- Add `rs1090::source::iqread::try_file_receiver` for fallible replay while
  retaining the existing `file_receiver` signature/logging behavior. Cancel
  idle replay reads when downstream closes.

### DF11 JSON alignment with uplink1030

- Emit `interrogator` as `"II0"`–`"II15"`, `"SI1"`–`"SI63"`, diagnostic
  `"SI0"` (unallocated), or `"invalid"`, instead of a tagged object. This
  patch-scoped schema adjustment changes Python/WASM output too; consumers
  using `.type`/`.value` must switch to the string.
- Continue reading legacy tagged objects and preserve absent/null identifiers
  without inventing II0. Reject noncanonical or out-of-range code strings.
- Keep full-width invalid syndromes in Rust/binary and legacy-object paths.
  Flat `"invalid"` loses the exact syndrome payload; report it as unavailable
  rather than presenting a fabricated zero in human-readable diagnostics.

## [0.8.0] - 2026-11-09

### Migration notes

- This minor release contains breaking Rust API changes: unavailable BDS20
  callsigns are now optional, and constructing `DF::AllCallReply` requires the
  new optional interrogator/syndrome fields. JSON consumers must tolerate absent
  callsigns; decoded BDS20 objects are still retained.
- `decode1090 file` now preserves input order and disables deduplication by
  default. Use `--input-order=false --deduplication 400` to restore the previous
  sorting/deduplication defaults. Position-reference update policy also changes
  as described below.
- Live matching retains original capture timestamps but may wait longer before
  emitting: default collection is 650 ms plus up to 200 ms of ready ordering,
  excluding processing/backpressure. No CPR limits or live SDR clocks are relaxed.

### HTTP message streaming

- Add `/stream` to the HTTP server for live decoded messages as server-sent
  events, using the same JSON as JSONL output and Redis. Slow clients may skip
  messages; this is a live feed, not durable history replay.

### Recorded IQ sources

- Update Desperado to 0.5.2, including its SDR shutdown fixes and new capture
  filename/format parsing support.
- Infer raw IQ sample rate, format and full UTC start from recognized capture
  filenames, including `.zst`, while preserving explicit rate/format overrides
  and legacy defaults for unknown names. Accept the upstream IQ format aliases.
- Reject unsupported sample rates, known non-1090 MHz centers, WAV containers
  and invalid explicit formats instead of silently misinterpreting the data.
  There is no automatic resampling or frequency translation.
- Warn when replay uses approximate file modification/creation time rather than
  a complete encoded UTC start. Date-only names do not imply midnight.
- Include each decoded preamble's sample offset in offline replay timestamps;
  advance by actual buffer lengths and stop when the output closes or reading
  fails. Preserve the public file receiver signature and live SDR timing.

### Configuration compatibility

- Restore legacy boolean `prevent_sleep` settings alongside named modes:
  `true` maps to non-forcing `warn`, and `false` to `none`.
- Keep `--prevent-sleep` optional and preserve the configured mode when the
  CLI flag is omitted. Test normal invocation without arguments, not only help.
- Report default configuration read/parse failures with their path instead of
  panicking and dumping the full TOML, which may contain credentials.
- Cover legacy boolean/named sleep settings and optional CLI arguments with
  inline regression tests.

### SeRo reception timing

- Use declared synchronized GPS time-of-week for SeRo message event timestamps,
  selecting the earliest usable reception while retaining client observation
  time separately. Keep uptime/unknown/unusable timing on the arrival fallback;
  trust protocol metadata without clock scoring or a new timing module.
- Resolve GPS week/day boundaries with checked conversion, preserve sensor IDs
  and frame contents, and skip reception metadata without a sensor identity.
- Preserve late reception timestamps without unsigned reorder-age underflow,
  clock offsets, changed CPR limits or native SDR clock reinterpretation.

### Message deduplication

- Drain pending groups as well as the emission buffer at input EOF; stop when
  the downstream consumer closes, including while input is idle.
- Add opt-in bounded BDS05 candidate association reports, distinguishing merged
  and split output groups, ambiguous repeated payloads and censored windows.
  Reports do not change timestamps, matching, clock offsets or CPR checks.
- Keep multiple active transmissions per payload. Require a unique compatible
  group, disjoint receiver identities across inputs and a capture-time span
  strictly below the threshold; preserve ambiguous and out-of-window late inputs.
- Use fixed monotonic collection deadlines and bounded ready ordering, including
  idle flushing. With 450/200 ms defaults, collection lasts 650 ms plus up to
  200 ms of ready ordering; arbitrarily stale sources still cannot guarantee
  global chronology. Zero threshold remains immediate (and disables reordering).
  Bound retained groups/messages and warn on early capacity flush instead of
  silently dropping input receptions.
- Share the single upstream grid observer through a callback. When a matched
  group includes a confirmed coarse clock and actual finer reported GNSS time,
  select that measured reception, preserving every original metadata entry.
  Do not synthesize midpoints, add offsets, change GPS eligibility or CPR rules.

### Beast input integrity and clock observations

- Preserve complete UDP datagrams and WS/tunnel chunks instead of truncating
  them to a 1 KiB scratch buffer. Parse complete short frames immediately,
  preserve fragmented escapes and legacy literal marker bytes, and discard
  unframed noise.
- Observe the known raw GPS timestamp grid per connection for UDP, WS and other
  Beast feeds. Require sustained distinct-tag/bin/span evidence and reset on
  contradictions; share resolution evidence with dedup without assuming
  rounding, applying a timestamp correction or promoting clock validity.

### Redis publication

- Batch unchanged JSON in the main loop, pipelining up to 16 messages or 64 KiB
  of payloads with a 5 ms first-message collection deadline. Keep normal message
  order and backpressure without an additional output task or queue.
- Reconnect after publication failures and warn before retrying uncertain
  batches, whose already-delivered prefix may repeat. A zero retry interval
  skips failed batches with a warning; Pub/Sub is not exactly-once delivery.
- Flush low-rate batches even without more input, allow quit to interrupt
  publication/retries, and bound final flushing to two seconds with unresolved
  counts. Warn when a cancelled query may be replayed during the final flush.
  Redis startup errors no longer echo connection URLs or credentials.

### SeRo source health

- Give unnamed SeRo subscriptions recognizable opaque labels instead of the
  aggregate `source-0000000000000000`, without changing individual sensor IDs
  or displaying access tokens. Respect explicit source aliases.
- Mark the feed connected after its authenticated stream and sensor metadata
  are ready, even before receiving frames. Associate setup/stream failures and
  unexpected EOF with that source instead of leaving it permanently connecting.
- Preserve the library's existing `receiver` API; add a connection callback,
  propagate gRPC stream errors and stop when the consumer closes. Report
  disabled SeRo support without dumping credentials; keep shutdown silent.

### Interactive sources

- Add an `s`/`S` sources panel alongside the aircraft table, showing existing
  source names, color-coded connection states and recent failure reasons.
  Preserve search input and the error overlay; hide stale failure reasons
  after recovery without deleting retained diagnostics.
- Use a consistent health snapshot outside its mutex when rendering the
  summary, sources and error history. Cap the sources panel at half the screen.
- Avoid arithmetic overflow when navigating the aircraft table before any
  aircraft have been received.

### DF11 decoding

- Export a typed `interrogator` in DF11 all-call replies. Keep the raw
  `crc_syndrome` internal (`serde(skip)`); the enum lives alongside the DF
  structures in `decode/mod.rs`, without a standalone DF11 module.
  Syndromes 0–15 identify II0–II15, 17–79 identify SI1–SI63; 16 is explicitly
  `invalid_si0`, and values above 79 remain `invalid` with their full syndrome.
  Invalid frames are retained, not silently masked or discarded. The textual
  decoder display also shows these fields. Legacy JSON without the new fields
  remains readable and does not invent II0. Rust construction of the
  `DF::AllCallReply` variant now requires the two additional optional fields;
  binary decoding always populates them.

### Streaming file output

- Automatically compress `.jsonl.zst` output in jet1090 and decode1090 (file,
  raw messages and CAT48), using a shared asynchronous writer. Flush compressor
  and file buffers every second, including idle periods; finalize on normal
  completion. Other filenames remain uncompressed.
- Preserve jet1090 append behavior using concatenated Zstandard frames and
  finalize on SIGINT/SIGTERM/SIGHUP in headless mode as well as interactive mode.
- Add `decode1090 follow capture.jsonl.zst` for incremental, flushed reading of
  growing compressed/plain files and appended sessions (reads existing content
  first; no rotation/truncation support). Avoid `zstd` CLI piped-input buffering
  which can delay the equivalent `tail | zstd -dc` pipeline at low traffic rates.

### File replay

- Default to recorded input order and zero deduplication. Use
  `--input-order=false` for timestamp sorting; combine it with
  `--deduplication 400` to restore the previous defaults.
- Support direct `.jsonl.zst` / `.csv.zst` input, including concatenated
  Zstandard frames; report corrupt or truncated compressed streams as errors.
- Share positional ADS-B dispatch and per-sensor reference updates with
  jet1090. `decode1090 file --update-position` follows the same below-5000-ft
  policy; without it, per-message updates are disabled. This replaces the
  previous unconditional below-1000-ft single-reference replay policy.
- Support recorded arrival-order replay with `--input-order` (requires zero
  deduplication). Reject input/output aliases, including hard links.
- Parse floating-point timestamps with round-trip precision; buffer output
  and propagate write errors rather than silently ignoring them.

### Bug Fixes

- Keep BDS 2,0 decoded when identification is empty or contains reserved
  characters: `AircraftIdentification.callsign` is now `Option<String>`.
  Unavailable values are `None` and omitted from JSON; the `bds20` object stays
  present. Valid callsigns serialize unchanged. Live aircraft state retains its
  last known callsign when a new identification is unavailable.
- Retain existing BDS20 inference precedence when identification is unavailable.
  Header-based winner selection is a heuristic, not proof against alternative
  unheadered layouts (e.g. BDS44 for payload `20000000000000`).

## 0.6.0

### Breaking Changes

- Emit BDS 6,5 ADS-B `version` as an integer (`0..=7`) instead of a string.

### BDS Inference

- **State-aware BDS inference engine** based on ASTERIX cat48 ground truth (#488):
  - Full state-aware inference replacing the previous stateless approach
  - Probability density model for BDS register classification
  - Penalty-based scoring to improve type disambiguation
  - Fixes incorrect inference on BDS 4,0, 5,0, 6,0 and 6,2 (#489, #490)
- Do not infer reserved BDS fields — avoids false positives on reserved register values
- New `bds-infer` feature flag to enable the full inference pipeline

### Bug Fixes

- Fix Python `decode_bds65()` decoding of full Mode S frames
- Fix interactive Ctrl+C exit: process could get stuck in background after shutdown was already requested (#487)
- Only spawn `crossterm` EventHandler in interactive mode — avoids spurious event polling in non-TTY contexts (#491)
- Register `/icao24` REST route and align documentation with actual endpoints (#492)

## 0.5.1

### Interactive Mode & Terminal Handling

- **Terminal restoration on crash/panic**:
  - Terminal now properly restores to normal state even when jet1090 crashes or panics
  - Prevents terminal corruption requiring manual `reset` command
  - Implementation using RAII drop guard pattern and panic hooks
- **Signal handling improvements**:
  - Graceful terminal restoration on SIGINT (Ctrl+C), SIGTERM (kill -15), and SIGHUP
  - Terminal state is properly cleaned up when process is terminated
  - Note: SIGKILL (kill -9) cannot be caught and will still require manual terminal reset

### SDR & Demodulator

- **6 MS/s demodulator support** (#444):
  - Add support for 6 MS/s sample rate (RTL-SDR Blog V4 native rate)
  - Refactor demodulator architecture for better maintainability
  - Automatic sample rate detection and appropriate demodulator selection
  - Improved performance and reduced CPU usage at higher sample rates

### Core Improvements

- **Graceful shutdown for async tasks**:
  - Implement coordinated shutdown for all async source receivers
  - Proper cleanup of SDR resources and network connections
  - 2-second timeout for task termination to prevent hangs
- **Code quality improvements**:
  - Extract magic numbers to named constants in CPR and altitude decoding
  - Improved code readability and maintainability

### Bug Fixes

- Fix redis publish timeout handling: retry instead of panic
- Fix npm publish authentication issues
- Implement `serde::Deserialize` for `TimedMessage`

## 0.5.0

### Interactive Mode Improvements

- Fix timestamp ordering and TUI freezes (#438)
  - Messages now processed in correct chronological order
  - Eliminates TUI rendering freezes during high message rates
- Add optional country flags column to TUI (#441)
  - Enable with `--flags` CLI option or `flags = true` in config
  - Visual country identification in aircraft table
- Expand Malta ICAO24 allocation to 0x4d2fff (#440)

### Build & Configuration

- Faster builds for release profile
- More default options in configuration files
- Clean up CLI arguments
- Remove unused `logging` feature from `deku` dependency (#442)
- Improve documentation on SDR detection

### SDR Support & Configuration

- **BREAKING**: Refactor SDR handling to use desperado 0.2.0 library (#416)
  - Unified device configuration with `DeviceConfig` pattern
  - Three feature flags: `rtlsdr`, `soapy`, `pluto` (replace old `sdr` feature)
  - Make desperado an optional dependency (only included with SDR features)
- **RTL-SDR improvements** (#416):
  - Device selection by index, manufacturer, product, or serial number
  - URL format: `rtlsdr://`, `rtlsdr://device_id=0`, `rtlsdr://serial=12345`
  - Configurable gain control (CLI and TOML config)
  - Bias-tee support with `--bias-tee` flag
  - TOML configuration example:
    ```toml
    [[sources.rtlsdr]]
    device_id = 0
    gain = 49.6
    bias_tee = true
    ```
- **SoapySDR improvements** (#416):
  - Bias-tee support (feature-gated, driver-dependent)
  - Device selection by serial number: `soapy://serial=...`
  - Configurable sample rate in TOML
- **PlutoSDR improvements** (#416):
  - Simplified to single `pluto://` scheme
  - Triple-slash URI support: `pluto:///ip:192.168.2.1` or `pluto:///usb:1.27.5`
- **I/Q file playback** (#416):
  - Support for recorded I/Q data files (cu8, cs8, cs16 formats)
  - URL format: `file:///path/to/recording.iq?format=cu8`
  - Timestamps calculated from file modification time
  - Tilde expansion (`~/`) support for file paths
- **Interactive mode improvements** (#416):
  - Add `--interactive-expire <seconds>` option for configurable aircraft display timeout
  - Add `--no-interactive-expire` flag to disable expiration (useful for IQ file playback)
  - Default: 30 seconds (backward compatible)
- **Build improvements** (#416):
  - Add libusb dependency configuration for cargo-dist (Linux: `libusb-dev`, macOS: `libusb`)
  - Clean builds with `--no-default-features`
  - Remove duplicated code (expanduser utility, config structs)

### Decoding Improvements

- **CPR decoding robustness improvements** (#434):
  - Fix surface positions decoded at wrong airport (up to 589km errors)
    - Surface messages now properly track airport reference changes
    - Reduces position errors by 98.8% in real flight data
  - Add speed validation: reject positions requiring >1200 km/h movement
  - Improve distance thresholds (50km → 500km context-aware validation)
  - Keep last good position on validation failure (prevents cascading failures)
  - decode1090: Sort messages by timestamp before processing (fixes out-of-order CPR pairing)
  - Bidirectional CPR pairing with 30-second timeout
  - Better type safety for reserved velocity fields in BDS 0,9
- Fix BDS 0,6 ground speed formula: movement codes 13-38 now use correct 0.5 kt steps instead of 0.25 kt per ICAO Doc 9871
  - Affected taxiing aircraft and slow ground movements (2-15 kt range)
- Fix altitude decoding to support negative altitudes for below-sea-level airports (EHAM, etc.) (#422, #424)
- Fix altitude field 0x000 (all-zeros) to return None instead of 0 per DO-260B spec (#425, #426)
  - Affects ~1.3% of Mode S messages with altitude unavailable
- **BREAKING**: Change AC13Field to wrap Option<i32> instead of i32 for proper "altitude unavailable" handling
- Fix invalid Gillham altitude patterns returning misleading 0 ft instead of None
- Reinforce pressure decode logic

### New Features

- **decode1090**: Add CSV (Beast format) support with auto-detection
  - Supports Beast protocol (0x1a 0x32/0x33) message parsing
  - Extracts RSSI signal strength from Beast format
  - Auto-detects CSV vs JSONL format
  - Works with compressed files (.7z, .gz)
- **rs1090**: Add MessageProcessor builder pattern for Comm-B sanitization
  - Centralized Comm-B data sanitization with CommBContext
  - Extensible design for future context-based validation
  - Eliminates code duplication across decode1090 and jet1090

### Testing & Quality

- Add comprehensive regression test suite in `tests/regression/`
  - Automated field-level comparison between decoder versions
  - Executive summary with change statistics and validation
  - Support for both JSONL and CSV Beast format inputs
  - Documentation and quickstart guides included
- **Python bindings**: Improve type annotations in rs1090 module (#436)
  - Add ParamSpec to unpickle_fun for better parameter type preservation
  - Remove unused type: ignore comments (pandas now properly typed)
  - Replace generic type: ignore with specific error codes
  - Reduces mypy errors from 23 to 0

### Documentation

- Add comprehensive ICAO Doc 9871 specification documentation across all 20 BDS decoder files
  - Every BDS register now includes ICAO table references and section numbers
  - All field encodings documented with formulas, ranges, and LSB resolutions

### Other

- Implement no_history_expire option (fix #391)
- Include README in Python package distribution
- Fix Docker release script
- Fix permission issue on npm.js publishing
- Slow down flake.lock auto-updates
- Remove unnecessary key with trusted publisher
- Fix tests after breaking changes

## 0.4.15

- Repository renamed from `rs1090` to `jet1090`
- Add Python 3.14 support (#402, #404)
- Upgrade deku from 0.18.1 to 0.20.2 (#380)
- New logo for the project
- Update platform name for macOS Intel builds
- Fail with clear error message if no data source is provided (fix #365)
- Serialization of reserved BDS 6,5 messages (#337, #338)
- Remove NODE_AUTH_TOKEN from npm publish workflow
- Revert to fixed gain for RTL-SDR ADS-B reception
- Trigger workflow on push to master only
- Multiple dependency updates and flake.lock updates

## 0.4.14

- Fix flake.nix for Linux and macOS compatibility
- Fix compilation issues with Rust 1.90.0
- Set automatic gain for RTL-SDR
- Update syntax for dev dependencies
- Fix for macOS linking issues in Nix flake
- Move aircraft database to rs1090 core library
- Fix WASM dependency issues
- Bump tonic and prost versions
- Bump Rust version
- Include docs.rs link in README
- Update cargo-dist and maturin
- Code refactoring

## 0.4.13

- Switch to ubuntu-22.04 for GitHub Actions runner

## 0.4.12

- Switch to ubuntu-22.04 for builds

## 0.4.11

- Internal release infrastructure updates

## 0.4.10

- Internal release infrastructure updates

## 0.4.9

- Add ssh tunnelling for Websocket and SeRo sources (#199, #200)
- Add support for ProxyCommand in SSH configuration
- Reuse existing SSH connections for efficiency
- Upgrade makiko library, try several identities for SSH authentication
- Fix documentation for sources
- Fix link in documentation

## 0.4.8

- Add option --update-db to download the latest aircraft database
- Add ssh tunnelling for TCP sources (#193)
- Fix for ubuntu-22.04 due to libsoapy version constraints
- Preparation for release

## 0.4.7

- Adjust filter behaviour for redis output
- Add French stride mappings for aircraft registrations
- Remove libssl dependency on Ubuntu, include arm64 target (#188)
- Publish to ghcr.io including arm64 support
- Add ghcr.io container image for both amd64 and arm64 architectures
- Remove South African stride mapping (no longer in use)
- Default filter behaviour adjustments

## 0.4.6

- Build target fixes

## 0.4.5

- Corner-case numerical problem in CPR decoding fix #153 (#154)
- Decode position from CPR with reference in Python binding (#163)
- Test suite for WASM bindings (#164)
- Update reference altitude threshold to below 5000ft (previously 1000ft was too low for some airports)
- Filter on SeRo sensors
- Add /airport route to REST API
- Add /track?icao24=...&since=... API endpoint with timestamp filtering
- Add airports and aircraft information query support in WASM binding
- Query airports functionality in WASM
- Refactor aircraft_information/pattern function for WASM API
- Upgrade cargo-dist with fix for issue #872
- GitHub Actions workflow fixes

## 0.4.4

- Dependency adjustments

## 0.4.3

- Add search bar (regex accepted) in jet1090 TUI based on callsign, icao24, registration, typecode, and receptor name
- Filter icao24 addresses and DF (Downlink Format) types in output
- Sensors/Receptors now have altitude field
- Catch more errors for BDS 0,5 and 6,5 decoding
- Improve error messages on various BDS types
- Switch to stdio for TUI, configure logging for soapysdr (#147)
- Possibility to filter messages by DF and icao24 address
- Publish to ghcr.io (fix #127)
- Add documentation for Arch Linux installation (#145)
- Remove unsafe code from codebase
- Improve README documentation
- Trigger Docker/GHCR actions on release tags

## 0.4.2

- Fix BDS 6,5 bug for DF 21 messages
- Implement WebAssembly bindings (#139)
- Move documentation pages to new structure
- Initial commit for jet1090 user documentation site
- Include shell completion for nushell
- Update Python version support

## 0.4.1

- Fix building scripts in GitHub releases

## 0.4.0

- Basic deduplication algorithm
- Support for SeRo system data source
- Adjust name aliases and serial numbers
- Major refactoring

## 0.3.9

- New data model
- allow to specify which rtlsdr to use
- fix log_file being ignored in config files
- prefer XDG_CONFIG_HOME if defined over system default, useful in MacOS
- Improve BDS inference based on ground truth messages
- add option to prevent laptop from sleeping
- improve error message when redis server is not reachable

## 0.3.8

- Adapt to Python 3.13
- Propagate errors on non-null CRC chcks

## 0.3.7

- Switch to uv

## 0.3.6

- Select rtl-sdr with arguments
- Typing issue on Redis publish after upgrade

## 0.3.5

- Do not attempt to decode Beast 0x34 messages (avoid errors)
- Fix error forwarding

## 0.3.4

- Major code adjustments following upgrade to deku 0.17.0
- Upgrade cargo-dist, maturin, change version semantics (shared version)

## 0.3.0

- Adjust size for MPSC channels
- Decode Beast format from a websocket source
- Decode RSSI in Beast format, and implement it for RTL-SDR
- Improvement in CPR decoding
- Shell completion
- Support for nix/flake
