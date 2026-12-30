//! Parquet output: one file every minute in a directory partitioned by date
//! (`date=2026-12-29/20261229T101000Z.parquet`), which can be queried as a
//! single table by DuckDB, Polars, etc. Files are merged every hour.
//!
//! The main loop only collects small batches of rows. Encoding, compression
//! and disk access happen in a dedicated blocking task. A Parquet file is not
//! readable before its footer is written, so files keep a `.part` extension
//! until they are complete.
mod compact;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ::parquet::arrow::ArrowWriter;
use chrono::{DateTime, NaiveDate, Utc};
use compact::Compactor;
use rs1090::parquet::{properties, record_batch, schema, Row};
use rs1090::prelude::*;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, timeout, Instant};

const MAX_ROWS: usize = 1024;
const COLLECT_FOR: Duration = Duration::from_secs(1);
/// Batches waiting for the disk before the main loop has to wait
const QUEUE: usize = 16;
/// Default duration covered by each file, in seconds
const INTERVAL: u64 = 60;
/// Wait for late messages before merging the files of the previous hour
const COMPACT_AFTER: Duration = Duration::from_secs(10);

struct OpenFile {
    writer: ArrowWriter<File>,
    part: PathBuf,
    path: PathBuf,
    date: NaiveDate,
    slot: i64,
}

fn datetime(timestamp: i64) -> io::Result<DateTime<Utc>> {
    DateTime::from_timestamp_micros(timestamp)
        .ok_or_else(|| io::Error::other("timestamp out of range"))
}

fn date_and_slot(
    timestamp: i64,
    interval: Duration,
) -> io::Result<(NaiveDate, i64)> {
    let slot = timestamp.div_euclid(interval.as_micros() as i64);
    Ok((datetime(timestamp)?.date_naive(), slot))
}

impl OpenFile {
    fn create(
        directory: &Path,
        timestamp: i64,
        interval: Duration,
    ) -> io::Result<Self> {
        let (date, slot) = date_and_slot(timestamp, interval)?;
        let name = datetime(timestamp)?.format("%Y%m%dT%H%M%SZ").to_string();
        let directory = directory.join(format!("date={date}"));
        fs::create_dir_all(&directory)?;

        // Never overwrite the output of a previous run
        let mut attempt = 0;
        let (file, part, path) = loop {
            let stem = match attempt {
                0 => name.clone(),
                n => format!("{name}-{n}"),
            };
            attempt += 1;
            let path = directory.join(format!("{stem}.parquet"));
            let part = directory.join(format!("{stem}.parquet.part"));
            if path.exists() {
                continue;
            }
            match File::create_new(&part) {
                Ok(file) => break (file, part, path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        let writer = ArrowWriter::try_new(file, schema(), Some(properties()))?;
        Ok(Self {
            writer,
            part,
            path,
            date,
            slot,
        })
    }

    /// Slightly late messages stay in the current file, unless they belong
    /// to the partition of the previous day.
    fn accepts(&self, timestamp: i64, interval: Duration) -> io::Result<bool> {
        let (date, slot) = date_and_slot(timestamp, interval)?;
        Ok(date == self.date && (slot == self.slot || slot + 1 == self.slot))
    }

    fn close(self) -> io::Result<()> {
        self.writer.into_inner()?.sync_all()?;
        fs::rename(self.part, self.path)
    }
}

struct Files {
    directory: PathBuf,
    interval: Duration,
    current: Option<OpenFile>,
    compactor: Compactor,
}

impl Files {
    fn close(&mut self) -> io::Result<()> {
        self.current.take().map_or(Ok(()), OpenFile::close)
    }

    fn write(&mut self, mut rows: Vec<Row>) -> io::Result<()> {
        rows.sort_by_key(|row| row.timestamp);
        let latest = rows.last().map(|row| row.timestamp);
        let mut rows = rows.as_slice();
        while let Some(first) = rows.first() {
            let file = match self.current.take() {
                Some(file)
                    if file.accepts(first.timestamp, self.interval)? =>
                {
                    file
                }
                previous => {
                    if let Some(file) = previous {
                        file.close()?;
                    }
                    OpenFile::create(
                        &self.directory,
                        first.timestamp,
                        self.interval,
                    )?
                }
            };
            let file = self.current.insert(file);
            let mut count = 1;
            while count < rows.len()
                && file.accepts(rows[count].timestamp, self.interval)?
            {
                count += 1;
            }
            let batch =
                record_batch(&rows[..count]).map_err(io::Error::other)?;
            file.writer.write(&batch)?;
            rows = &rows[count..];
        }
        if let Some(latest) = latest {
            self.compactor.run_before(datetime(latest)? - COMPACT_AFTER);
        }
        Ok(())
    }
}

fn write_files(
    files: &mut Files,
    mut rx: mpsc::Receiver<Vec<Row>>,
    runtime: Handle,
) -> io::Result<()> {
    loop {
        match runtime
            .block_on(async { timeout(files.interval, rx.recv()).await })
        {
            Ok(Some(rows)) => files.write(rows)?,
            Ok(None) => return files.close(),
            // Silent feed: make the last messages available
            Err(_) => {
                files.close()?;
                files.compactor.run_before(Utc::now() - COMPACT_AFTER);
            }
        }
    }
}

type Writer = (mpsc::Sender<Vec<Row>>, JoinHandle<io::Result<()>>);

/// Batches owned by the main loop, similar to those sent to Redis.
pub(crate) struct Batch {
    rows: Vec<Row>,
    deadline: Option<Instant>,
    /// Closed after the first failure
    writer: Option<Writer>,
}

impl Batch {
    /// `interval` is the duration covered by each file, in seconds.
    pub(crate) fn new(
        directory: PathBuf,
        interval: Option<u64>,
    ) -> io::Result<Self> {
        let interval = interval.unwrap_or(INTERVAL);
        // Each file belongs to a single hour
        if interval == 0 || 3600 % interval != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("parquet_interval must divide 3600, not {interval}"),
            ));
        }
        fs::create_dir_all(&directory)?;
        let (tx, rx) = mpsc::channel(QUEUE);
        let runtime = Handle::current();
        let task = tokio::task::spawn_blocking(move || {
            // Files of the previous runs are merged with the first messages
            let mut files = Files {
                compactor: Compactor::new(directory.clone()),
                directory,
                interval: Duration::from_secs(interval),
                current: None,
            };
            let result = write_files(&mut files, rx, runtime);
            files.compactor.stop();
            result
        });
        Ok(Self {
            rows: Vec::with_capacity(MAX_ROWS),
            deadline: None,
            writer: Some((tx, task)),
        })
    }

    pub(crate) fn push(&mut self, msg: &TimedMessage) {
        self.deadline
            .get_or_insert_with(|| Instant::now() + COLLECT_FOR);
        self.rows.push(Row::from(msg));
    }

    /// Selected before new input so that batches remain bounded.
    pub(crate) async fn ready(&self) {
        match self.deadline {
            Some(_) if self.rows.len() >= MAX_ROWS => {}
            Some(deadline) => sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }

    pub(crate) async fn flush(&mut self) -> io::Result<()> {
        self.deadline = None;
        if self.rows.is_empty() {
            return Ok(());
        }
        let rows =
            std::mem::replace(&mut self.rows, Vec::with_capacity(MAX_ROWS));
        if let Some((tx, _)) = &self.writer {
            if tx.send(rows).await.is_ok() {
                return Ok(());
            }
        }
        // The task only stops early because of an error
        self.join().await?;
        Err(io::Error::other("Parquet writer stopped"))
    }

    async fn join(&mut self) -> io::Result<()> {
        match self.writer.take() {
            Some((tx, task)) => {
                drop(tx);
                task.await.map_err(io::Error::other)?
            }
            None => Ok(()),
        }
    }

    /// Write pending messages and complete the current file.
    pub(crate) async fn finish(mut self) -> io::Result<()> {
        self.flush().await?;
        self.join().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use arrow_array::cast::AsArray;
    use arrow_array::types::{
        Decimal128Type, Int32Type, TimestampMicrosecondType,
    };
    use arrow_array::{Array, RecordBatch};
    use rs1090::decode::SensorMetadata;
    use std::sync::atomic::AtomicBool;

    /// 2026-12-29T10:00:00Z
    const T0: f64 = 1_798_538_400.0;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("jet1090-parquet-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
        /// Relative paths of all files, sorted
        fn files(&self) -> Vec<String> {
            let mut files: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|d| d.unwrap().path())
                .filter(|d| d.is_dir())
                .flat_map(|d| fs::read_dir(d).unwrap())
                .map(|f| {
                    let path = f.unwrap().path();
                    path.strip_prefix(&self.0).unwrap().display().to_string()
                })
                .collect();
            files.sort();
            files
        }
        fn read(&self, name: &str) -> RecordBatch {
            let file = File::open(self.0.join(name)).unwrap();
            ParquetRecordBatchReaderBuilder::try_new(file)
                .unwrap()
                .build()
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn message(timestamp: f64, frame: &str) -> TimedMessage {
        let frame = hex::decode(frame).unwrap();
        let message = Message::try_from(frame.as_slice()).ok();
        let sensor = |serial| SensorMetadata {
            system_timestamp: timestamp,
            gnss_timestamp: None,
            nanoseconds: None,
            rssi: Some(-12.5),
            snr: None,
            serial,
            name: Some("test".to_string()),
        };
        TimedMessage {
            timestamp,
            frame,
            message,
            metadata: vec![sensor(u64::MAX), sensor(1)],
            decode_time: None,
        }
    }
    const CALLSIGN: &str = "8d406b902015a678d4d220aa4bda";

    #[tokio::test]
    async fn values_survive_a_round_trip() {
        let dir = TempDir::new("values");
        let mut batch = Batch::new(dir.0.clone(), Some(600)).unwrap();
        batch.push(&message(T0 + 0.123456, CALLSIGN));
        // DF20: both the altitude and the Comm-B register are kept
        batch.push(&message(T0 + 1.0, "a0001838201584f23468207cdfa5"));
        batch.finish().await.unwrap();

        assert_eq!(dir.files(), ["date=2026-12-29/20261229T100000Z.parquet"]);
        let rows = dir.read(&dir.files()[0]);
        assert_eq!(rows.num_rows(), 2);
        assert_eq!(rows.schema().fields(), schema().fields());
        let file = File::open(dir.0.join(&dir.files()[0])).unwrap();
        let reader = ParquetRecordBatchReaderBuilder::try_new(file).unwrap();
        let key_values = reader
            .metadata()
            .file_metadata()
            .key_value_metadata()
            .unwrap();
        assert!(key_values.iter().any(|kv| {
            kv.key == "jet1090.schema_version"
                && kv.value.as_deref() == Some("1")
        }));
        let text = |name: &str, row| {
            rows.column_by_name(name)
                .unwrap()
                .as_string::<i32>()
                .value(row)
                .to_string()
        };
        assert_eq!(text("icao24", 0), "406b90");
        assert_eq!(text("bds", 0), "08");
        assert_eq!(text("callsign", 0), "EZY85MH");
        assert_eq!(text("bds", 1), "20");
        let frames = rows.column_by_name("frame").unwrap();
        assert_eq!(hex::encode(frames.as_binary::<i32>().value(0)), CALLSIGN);
        let altitude = rows.column_by_name("altitude").unwrap();
        assert!(altitude.is_null(0));
        assert_eq!(altitude.as_primitive::<Int32Type>().value(1), 38000);

        let metadata = rows.column_by_name("metadata").unwrap();
        let sensors = metadata.as_list::<i32>().value(0);
        let serial = sensors.as_struct().column_by_name("serial").unwrap();
        let serial = serial.as_primitive::<Decimal128Type>();
        assert_eq!(serial.value(0), i128::from(u64::MAX));
        assert_eq!(serial.value(1), 1);
    }

    #[tokio::test]
    async fn files_rotate_and_never_overwrite() {
        let dir = TempDir::new("rotate");
        for _ in 0..2 {
            let mut batch = Batch::new(dir.0.clone(), Some(600)).unwrap();
            batch.push(&message(T0 + 599.0, CALLSIGN));
            batch.flush().await.unwrap();
            batch.push(&message(T0 + 601.0, CALLSIGN));
            batch.flush().await.unwrap();
            // late by a few seconds: no new file
            batch.push(&message(T0 + 598.0, CALLSIGN));
            batch.finish().await.unwrap();
        }
        assert_eq!(
            dir.files(),
            [
                "date=2026-12-29/20261229T100959Z-1.parquet",
                "date=2026-12-29/20261229T100959Z.parquet",
                "date=2026-12-29/20261229T101001Z-1.parquet",
                "date=2026-12-29/20261229T101001Z.parquet",
            ]
        );
        assert_eq!(dir.read(&dir.files()[3]).num_rows(), 2);
    }

    #[tokio::test]
    async fn partitions_only_hold_their_own_date() {
        let dir = TempDir::new("midnight");
        let midnight = T0 + 14.0 * 3600.0;
        let mut batch = Batch::new(dir.0.clone(), Some(600)).unwrap();
        batch.push(&message(midnight + 1.0, CALLSIGN));
        batch.push(&message(midnight - 1.0, CALLSIGN));
        batch.finish().await.unwrap();
        assert_eq!(
            dir.files(),
            [
                "date=2026-12-29/20261229T235959Z.parquet",
                "date=2026-12-30/20261230T000001Z.parquet",
            ]
        );
    }

    fn timestamps(batch: &RecordBatch) -> Vec<i64> {
        let column = batch.column_by_name("timestamp").unwrap();
        let column = column.as_primitive::<TimestampMicrosecondType>();
        column.values().iter().map(|t| t / 1_000_000).collect()
    }

    /// Wait for the compaction thread
    async fn wait_for(dir: &TempDir, files: &[&str]) {
        for _ in 0..500 {
            if dir.files() == files {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(dir.files(), files);
    }

    #[tokio::test]
    async fn files_are_merged_after_the_hour() {
        let dir = TempDir::new("compact");
        let mut batch = Batch::new(dir.0.clone(), None).unwrap();
        for seconds in [3400., 3470., 3599., 3600.5, 3609.] {
            batch.push(&message(T0 + seconds, CALLSIGN));
            // late message: same file
            batch.push(&message(T0 + seconds - 1., CALLSIGN));
            batch.flush().await.unwrap();
        }
        // Nothing happens in the first seconds, then the previous hour is
        // merged while the current file is still open
        batch.push(&message(T0 + 3611., CALLSIGN));
        batch.flush().await.unwrap();
        wait_for(
            &dir,
            &[
                "date=2026-12-29/20261229T10Z.parquet",
                "date=2026-12-29/20261229T110000Z.parquet.part",
            ],
        )
        .await;
        let t0 = T0 as i64;
        let merged = dir.read("date=2026-12-29/20261229T10Z.parquet");
        assert_eq!(merged.schema().fields(), schema().fields());
        assert_eq!(
            timestamps(&merged),
            [3399, 3400, 3469, 3470, 3598, 3599, 3599].map(|t| t0 + t)
        );
        batch.finish().await.unwrap();
        assert_eq!(dir.files().len(), 2);
        // The current hour is left for later
        assert_eq!(
            timestamps(&dir.read(&dir.files()[1])),
            [3600, 3608, 3609, 3611].map(|t| t0 + t)
        );
    }

    #[tokio::test]
    async fn interrupted_compaction_has_no_duplicates() {
        let dir = TempDir::new("resume");
        let mut batch = Batch::new(dir.0.clone(), None).unwrap();
        batch.push(&message(T0, CALLSIGN));
        batch.push(&message(T0 + 60., CALLSIGN));
        batch.finish().await.unwrap();
        let sources = dir.files();
        assert_eq!(sources.len(), 2);
        let path = |name: &str| dir.0.join(name);
        let saved = fs::read(path(&sources[1])).unwrap();
        let running = AtomicBool::new(false);
        let merged = "date=2026-12-29/20261229T10Z.parquet";

        // Current hour, or stopped: the sources are still there
        compact::compact(&dir.0, "20261229T10", &running).unwrap();
        assert_eq!(dir.files(), sources);
        compact::compact(&dir.0, "20261229T11", &AtomicBool::new(true))
            .unwrap();
        assert_eq!(dir.files(), sources);

        compact::compact(&dir.0, "20261229T11", &running).unwrap();
        assert_eq!(dir.files(), [merged]);
        // As if the process had stopped before deleting the second source
        fs::write(path(&sources[1]), &saved).unwrap();
        compact::compact(&dir.0, "20261229T11", &running).unwrap();
        assert_eq!(dir.files(), [merged]);
        assert_eq!(dir.read(merged).num_rows(), 2);

        // Other files are neither merged nor deleted
        let unreadable = "date=2026-12-29/20261229T100500Z.parquet";
        fs::write(path(unreadable), "not Parquet").unwrap();
        compact::compact(&dir.0, "20261229T11", &running).unwrap();
        assert_eq!(dir.files(), [unreadable, merged]);

        // Later files of the same hour do not overwrite the merged one
        let mut batch = Batch::new(dir.0.clone(), None).unwrap();
        batch.push(&message(T0 + 120., CALLSIGN));
        batch.finish().await.unwrap();
        compact::compact(&dir.0, "20261229T11", &running).unwrap();
        assert_eq!(
            dir.files(),
            [unreadable, "date=2026-12-29/20261229T10Z-1.parquet", merged]
        );
        assert_eq!(dir.read(merged).num_rows(), 2);
    }

    #[tokio::test]
    async fn interval_must_divide_an_hour() {
        let dir = TempDir::new("interval");
        for interval in [0, 7, 7200] {
            assert!(Batch::new(dir.0.clone(), Some(interval)).is_err());
        }
    }

    #[tokio::test]
    async fn write_errors_are_reported() {
        let dir = TempDir::new("error");
        let mut batch = Batch::new(dir.0.clone(), Some(600)).unwrap();
        // The partition cannot be created
        fs::write(dir.0.join("date=2026-12-29"), "").unwrap();
        batch.push(&message(T0, CALLSIGN));
        assert!(batch.finish().await.is_err());
        fs::remove_file(dir.0.join("date=2026-12-29")).unwrap();
    }
}
