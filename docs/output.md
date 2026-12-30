# Serving real-time decoded data

## Output in the terminal

- The `--verbose` option dumps JSON entries to the terminal as messages are received.
- The `--interactive` option is similar to the `dump1090 --interactive` and provides a table view of the visible aircraft. For example the following snapshot can be obtained with a locally connected dongle with `jet1090 --interactive rtlsdr://`

![jet1090 table view](images/jet1090-table.png)

Both options are incompatible and `--interactive` has the priority.

Press `s` or `S` to show or hide the **Sources** panel below the aircraft table.
It uses the existing source names (stable identifiers for unnamed sources) and
shows their current state: `●` connected, `○` connecting, `↻` reconnecting or
`✕` failed. Reconnecting/failed sources also show their most recent retained
diagnostic; it is no longer displayed there after recovery. The panel takes
at most half the terminal height, keeping the aircraft table visible.

A SeRo entry represents a subscription containing multiple sensors. Without
an explicit `name`, it uses an opaque `SeRo-…` subscription label, not a sensor
serial number. It becomes connected once the authenticated stream and sensor
metadata are ready, even while idle; failures are attributed to that entry.
Individual sensor identifiers in decoded messages are unchanged.

The `e` key opens the retained warning/error history; `Esc` closes it. Showing
sources does not acknowledge unread errors. While entering a `/` search, `s`
and `S` remain search text rather than toggling the panel.

In the table view, aircraft can be sorted by:

| key |                                         |
| --- | --------------------------------------- |
| `.` | number of messages (`count`), _default_ |
| `A` | altitude                                |
| `C` | callsign                                |
| `F` | first timestamp                         |
| `L` | last timestamp                          |
| `V` | vertical rate                           |
| `-` | ascending/descending order              |

## Output as a JSON file

The `-o` or `--output` option enables the dumping of decoded messages to a file in the JSON line format.

If the filename ends in `.jsonl.zst`, output is automatically compressed with
Zstandard. All other filenames keep the existing uncompressed behavior.

```sh
jet1090 --output capture.jsonl.zst tcp://127.0.0.1:30005
decode1090 follow capture.jsonl.zst
```

The compressor and file buffers are flushed approximately every second, even
when no new messages arrive, so the file can be followed while it is still
being written. `decode1090 follow` reads from the **first byte**, displaying
existing records before following additions without re-decoding their frames.
It accepts plain JSONL too and stops with Ctrl-C. The file must already exist;
rotation/replacement and truncation are not supported.

A plain `tail -f` cannot start arbitrarily inside a compressed frame. The
`tail -c +1 -f file.jsonl.zst | zstd -dc` pipeline reads from the beginning but
can lag at low traffic rates because the `zstd` CLI buffers piped input.
`decode1090 follow` instead reads incrementally and flushes decoded output
immediately. Further downstream pipes may still add their own buffering.

`jet1090` retains its append behavior: restarting with the same output filename
adds another Zstandard frame. The `zstd` CLI and `decode1090 file` accept these
concatenated frames. Graceful shutdown (including SIGINT/SIGTERM in headless
mode) finalizes the current frame. Forced termination such as SIGKILL or power
loss may leave an unfinished final frame. `decode1090` also supports automatic
`.jsonl.zst` output, but overwrites its output file as before rather than appending.

That format is easily accessible from several libraries across programming languages:

=== "Pandas (Python)"

    ```python
    import pandas as pd

    df = pd.read_json("output.jsonl", lines=True)
    ```

=== "Polars (Python)"

    ```python
    import polars as pl

    df = pl.read_ndjson("output.jsonl")
    ```

=== "Polars (Rust)"

    You will need the `lazy` and `ndjson` (new line delimited JSON) features:

    ```toml
    [dependencies]
    polars = { version = "0.34", features = ["lazy", "ndjson"] }
    ```

    ```rust
    use polars::prelude::*;

    let df = LazyFrame::scan_ndjson("output.jsonl", ScanArgsNdJson::default())?
        .collect()?;
    ```

=== "JavaScript"

    ```javascript
    data = fetch("output.jsonl")
      .then(response => response.text())
      .then(text => text.split("\n").filter(line => line.trim() !== "").map(JSON.parse));
    ```

=== "R"

    ```R
    library(ndjson)

    df <- ndjson::stream_in("output.jsonl")
    ```

## Output as Parquet files

The `--output-parquet` option writes messages in a directory of
[Parquet](https://parquet.apache.org/) files, a compressed columnar format which
many tools can query like a database, without any server:

```sh
jet1090 --output-parquet ~/adsb ws://localhost:9876/1234
```

A new file starts every minute, in one folder per (UTC) day. Shortly after each
hour, the files of the previous hour are merged into a single one:

```text
adsb/date=2026-12-29/20261229T09Z.parquet
adsb/date=2026-12-29/20261229T100000Z.parquet
adsb/date=2026-12-29/20261229T100100Z.parquet
adsb/date=2026-12-29/20261229T100200Z.parquet.part
```

The `.part` file is being written: it is not readable before it is complete, and
remains unusable after a crash or a power loss. Combine this option with
`--output` if you cannot afford to lose the last minute, or if you need to
follow messages as they arrive. Existing files are never overwritten.

Use `--parquet-interval` to change the duration of the small files, in seconds
(60 by default). It must divide an hour: 10, 300, 3600, etc.

Files left by a previous run are merged as well when jet1090 starts again. A
query running at the very moment when files are merged may fail, or count
messages twice: run it again.

=== "DuckDB"

    ```sql
    SELECT timestamp, altitude, groundspeed
    FROM 'adsb/**/*.parquet'
    WHERE icao24 = '484175' AND date = '2026-12-29'
    ORDER BY timestamp;
    ```

=== "Polars (Python)"

    ```python
    import polars as pl

    df = (
        pl.scan_parquet("adsb/**/*.parquet", hive_partitioning=True)
        .filter(pl.col("icao24") == "484175")
        .collect()
    )
    ```

There is one row per message, with the following columns:

| columns                                 | description                                                       |
| --------------------------------------- | ----------------------------------------------------------------- |
| `timestamp`                             | UTC, with a precision of 1 µs                                     |
| `frame`                                 | the raw message (binary)                                          |
| `icao24`, `df`, `bds`                   | `bds` is comma-separated (`50,60`) if a Comm-B reply is ambiguous |
| `tisb`                                  | type of DF18 message, e.g. `ADSB_ES_NT` or `TISB_FINE`            |
| `callsign`, `squawk`                    |                                                                   |
| `latitude`, `longitude`, `altitude`     | degrees, feet                                                     |
| `groundspeed`, `track`, `vertical_rate` | knots, degrees, feet/min                                          |
| `ias`, `tas`, `mach`, `heading`, `roll` | knots, degrees                                                    |
| `vrate_barometric`, `vrate_inertial`    | feet/min, from BDS 6,0                                            |
| `selected_altitude`                     | feet                                                              |
| `selected_altitude_fms`                 | feet, from BDS 4,0                                                |
| `nacp`                                  | navigation accuracy category for position                         |
| `metadata`                              | list of receptions: timestamps, `rssi`, `snr`, `serial`, `name`   |

The metadata of each file contains `jet1090.version` and `jet1090.schema_version`
(currently 1).

Other decoded fields are only available in the JSON output, but they can be
decoded again from `frame`.

### Convert existing captures

`decode1090 file` writes the same columns if the output filename ends in
`.parquet`. It accepts the same inputs (plain or compressed JSONL, Beast CSV) and
options as for JSONL output:

```sh
decode1090 file capture.jsonl.zst --reference LFBO --output capture.parquet
```

The result is a single file, with messages in the order of the input unless
`--input-order=false` is set. Messages are decoded again, so provide the same
reference as in the original recording.

## DF11 interrogator identifiers

DF11 `interrogator` is a flat string, shared with uplink1030:

- `"II0"` through `"II15"`: Interrogator Identifier codes.
- `"SI1"` through `"SI63"`: Surveillance Identifier codes.
- `"SI0"`: the **unallocated** SI0 bit pattern, retained for diagnostics.
- `"invalid"`: a CRC syndrome outside the permitted II/SI range.

The full 24-bit syndrome is used when decoding; it is never masked into a
plausible identifier. `II0` also covers acquisition squitters and intermode
all-call replies: it neither identifies one radar nor proves a preceding UF11.
Code equality alone does not establish an interrogation/reply association.

This replaces the emitted object form, for example
`{"type":"II","value":0}` becomes `"II0"`. Consumers reading `.type`/`.value`
must switch to the string. Rust archive readers continue to accept old objects;
a missing or null identifier stays absent and never becomes `II0`. Python and
WASM decoded outputs use the same flat strings.

Rust retains `Invalid(u32)` for binary and legacy-object diagnostics, so a known
invalid syndrome still displays as `invalid (0x00005c)`, for example. Flat
`"invalid"` does not carry that payload: after reading it, diagnostics report
`invalid (syndrome unavailable)` rather than claiming the syndrome was zero.
Re-decode the original `frame` if the exact syndrome is needed. Invalid-code
JSON round-trips preserve the JSON, not necessarily the in-memory payload.

## REST API

If a `--serve-port` option is set, a REST API is set on `0.0.0.0` on the port of your choice.

The following endpoint are provided:

- `/`: returns an index page with the available routes
- `/icao24`: returns a list of all visible `icao24` identifiers
- `/all`: returns a list of all state vectors (the last valid field for each aircraft)
- `/track?icao24=xxx`: returns a list of all received messages for a given aircraft.
- `/sensors`: returns information about all sensors
- `/airports?q=xxx`: returns a list of airports matching the query string
- `/stream`: a live feed of decoded messages as [server-sent events](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events) (see below)

!!! warning

    By default, all the history remains accessible until the program exits but this behaviour can drain your RAM memory quickly if you see many aircraft. You can use the `--history-expire` parameter to limit the history to a number of minutes before the current time.

    You can also completely deactivate the storing of messages with the `--history-expire 0` option.

## Receiver statistics

For SDR and IQ file sources, each sensor returned by `/sensors` has a `demod`
field, updated for every second of signal (counted in samples, so that file
replays give the same figures as live receivers). Levels are in dBFS, on the
same scale as the `rssi` of messages.

| Field                                      | Meaning                                                                                  |
| ------------------------------------------ | ---------------------------------------------------------------------------------------- |
| `timestamp`, `duration`                    | end and duration of the window, in seconds                                               |
| `noise_floor`                              | median sample power (dBFS)                                                               |
| `clipped`                                  | fraction of samples with I or Q above 98% of full scale                                  |
| `signal`                                   | `p10`, `p50`, `p90` and `max` level of accepted messages (dBFS)                          |
| `snr`                                      | median message level above the noise floor (dB)                                          |
| `strong_signals`                           | messages above -3 dBFS: if many, the gain is probably too high                           |
| `preambles_detected`, `preambles_retained` | preambles found, then kept after the signal-to-noise and pulse checks                    |
| `messages`, `message_rate`                 | messages passing CRC and address validation, in total and per second                     |
| `cpu_load`                                 | demodulation time over signal duration: above 1, the receiver cannot keep up             |
| `sample_deficit`                           | live receivers only: samples missing since the start, estimated against the system clock |

Messages from these sources also have a `snr` field in their metadata: the
signal level (`rssi`) above the noise floor of the last second, in dB. It is
absent during the first second of signal.

## Live stream

The `/stream` endpoint pushes every decoded message as it arrives, in the same JSON format as the `.jsonl` output and the Redis feed. It uses server-sent events, so any browser can consume it without extra libraries:

```javascript
const source = new EventSource("http://localhost:8080/stream");
source.onmessage = (event) => console.log(JSON.parse(event.data));
```

The `--df-filter` and `--aircraft-filter` options apply before the stream, so a message excluded there never reaches any subscriber.

A client that reads too slowly is moved to the live edge of the feed and misses the messages in between. The decoder never waits for a client.

## WebSocket

(not yet supported)

## Redis pub/sub

If the `--redis-url` is set, all messages are sent to the Redis pub/sub instance.

The default topic is `jet1090` but it can be overridden with the `--redis-topic` option.

Receiver statistics of SDR and IQ file sources (see above) are published once
per second and per sensor on a second topic, the message topic followed by
`:sensors` (`jet1090:sensors` by default):

```json
{"serial": 8329717093191567226, "name": null, "demod": {"noise_floor": -45.15, "snr": 19.9, "messages": 100, ...}}
```

The main loop pipelines up to 16 messages or 64 KiB of combined JSON payloads,
with a 5 ms collection deadline from the first message. There is no separate
publication task or additional queue. A larger individual payload is sent whole
in its own batch; these limits are not a fixed total process-memory cap.
Flushing runs between messages, with due batches prioritized over new input;
current-message processing, scheduling and network time are additional to the
deadline.

JSON contents and capture timestamps are unchanged. Without transport errors,
publication preserves emission order. The main loop waits for acknowledgements
once per batch, and pauses during flushing or retries. Redis, `/stream`, file
output and history are not an atomic transaction.

`--redis-retry-interval` controls retries (default: 5 seconds). On failure the
publisher reconnects and retries the pending batch before advancing. A connection
failure can leave delivery uncertain: an already-published prefix may be replayed,
and a warning reports this possibility. Setting the interval to `0` skips a
failed batch with a warning instead. Redis Pub/Sub is not durable or exactly-once
subscriber delivery.

Normal shutdown flushes the pending batch. Flushing is bounded to
two seconds; a timeout reports unacknowledged messages, which may already
have reached Redis, and produces an unsuccessful exit. This covers accepted JSON
output, not every upstream radio frame still in a source or deduplication buffer.

You may run a Redis server as a Docker or podman instance:

=== "Docker"

    ```sh
    docker run -d --rm --name redis -p 6379:6379 -p 8001:8001 redis/redis-stack:latest
    ```

=== "podman"

    ```sh
    podman run -d --rm --name redis -p 6379:6379 -p 8001:8001 redis/redis-stack:latest
    ```

You may check messages are incoming through the web interface on `http://localhost:8001` or with a redis CLI client, for instance:

```sh
$ uvx iredis
Installed 11 packages in 51ms
iredis  1.15.0 (Python 3.13.1)
redis-server  7.4.1
Home:   https://iredis.xbin.io/
Issues: https://github.com/laixintao/iredis/issues
127.0.0.1:6379> psubscribe jet1090
# messages should be incoming here
```
