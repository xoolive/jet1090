//! Merge the small files of each past hour into a single one
//! (`date=2026-12-29/20261229T10Z.parquet`).
//!
//! The merged file only appears when it is complete, right before its sources
//! are deleted. It contains the names of its sources, in order to finish the
//! job if jet1090 stops in between: messages are never lost, nor duplicated.
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use ::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use ::parquet::arrow::ArrowWriter;
use ::parquet::file::metadata::KeyValue;
use chrono::{DateTime, Utc};
use regex::Regex;
use rs1090::parquet::{properties, schema};
use tracing::{info, warn};

/// Names and sizes of the files merged in this one
const SOURCES: &str = "jet1090.compacted_from";
const BATCH_ROWS: usize = 8192;

/// Comparable with the beginning of filenames
fn hour_name(datetime: DateTime<Utc>) -> String {
    datetime.format("%Y%m%dT%H").to_string()
}

/// Runs in its own thread, not to delay the files being written.
pub(super) struct Compactor {
    directory: PathBuf,
    last: Option<String>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Compactor {
    pub(super) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            last: None,
            stop: Arc::default(),
            thread: None,
        }
    }

    /// Merge the files of all hours before the one of `now`, unless already
    /// done. If the previous task is still running, wait for the next call.
    pub(super) fn run_before(&mut self, now: DateTime<Utc>) {
        let hour = hour_name(now);
        if self.last.as_ref().is_some_and(|last| *last >= hour)
            || self.thread.as_ref().is_some_and(|t| !t.is_finished())
        {
            return;
        }
        self.last = Some(hour.clone());
        let directory = self.directory.clone();
        let stop = self.stop.clone();
        self.thread = Some(std::thread::spawn(move || {
            if let Err(error) = compact(&directory, &hour, &stop) {
                // The small files remain valid: try again next hour
                warn!(%error, "Parquet compaction failed");
            }
        }));
    }

    /// Abandon the current task: the next run will start it again.
    pub(super) fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread {
            let _ = thread.join();
        }
    }
}

/// Merge the small files of all hours before `hour` (e.g. `20261229T10`).
pub(super) fn compact(
    directory: &Path,
    hour: &str,
    stop: &AtomicBool,
) -> io::Result<()> {
    // Released by the system if the process stops
    let lock = File::options()
        .create(true)
        .append(true)
        .open(directory.join(".compact.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        // Another jet1090 is already on it
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error),
    }

    let small = Regex::new(r"^(\d{8}T\d{2})\d{4}Z(-\d+)?\.parquet$")
        .expect("valid regex");
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("date=")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let mut hours: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for file in fs::read_dir(entry.path())? {
            let file = file?;
            let name = file.file_name();
            if let Some(found) = small.captures(&name.to_string_lossy()) {
                if &found[1] < hour {
                    let files = hours.entry(found[1].to_string()).or_default();
                    files.push(file.path());
                }
            }
        }
        for (name, mut files) in hours {
            files.sort();
            merge(&entry.path(), &name, files, stop)?;
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Identifies a source in the metadata of the merged file
fn identity(path: &Path) -> io::Result<String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok(format!("{name}:{}", fs::metadata(path)?.len()))
}

fn reader(path: &Path) -> io::Result<ParquetRecordBatchReaderBuilder<File>> {
    Ok(ParquetRecordBatchReaderBuilder::try_new(File::open(path)?)?)
}

/// The sources of a merged file
fn sources(path: &Path) -> io::Result<Vec<String>> {
    let reader = reader(path)?;
    let metadata = reader.metadata().file_metadata().key_value_metadata();
    Ok(metadata
        .into_iter()
        .flatten()
        .filter(|kv| kv.key == SOURCES)
        .filter_map(|kv| kv.value.as_deref())
        .flat_map(|value| value.split(','))
        .map(String::from)
        .collect())
}

fn merge(
    directory: &Path,
    hour: &str,
    mut files: Vec<PathBuf>,
    stop: &AtomicBool,
) -> io::Result<()> {
    // Never overwrite a previous file: late messages, or replayed captures
    let mut attempt = 0;
    let path = loop {
        let path = directory.join(match attempt {
            0 => format!("{hour}Z.parquet"),
            n => format!("{hour}Z-{n}.parquet"),
        });
        if !path.exists() {
            break path;
        }
        // Interrupted before the sources were deleted
        let done = sources(&path)?;
        let mut remaining = Vec::new();
        for file in files {
            if done.contains(&identity(&file)?) {
                fs::remove_file(file)?;
            } else {
                remaining.push(file);
            }
        }
        files = remaining;
        attempt += 1;
    };

    // Leave unreadable files and those of other versions as they are
    files.retain(|file| match reader(file) {
        Ok(reader) if reader.schema().fields() == schema().fields() => true,
        Ok(_) => {
            warn!(file = %file.display(), "Not compacted: other schema");
            false
        }
        Err(error) => {
            warn!(file = %file.display(), %error, "Not compacted");
            false
        }
    });
    if files.is_empty() {
        return Ok(());
    }

    let part = path.with_extension("parquet.part");
    let rows = match write(&part, &files, stop) {
        Ok(Some(rows)) => rows,
        result => {
            let _ = fs::remove_file(&part);
            return result.map(|_| ());
        }
    };
    fs::rename(&part, &path)?;
    // Directories cannot be synchronized on all systems
    let _ = File::open(directory).and_then(|d| d.sync_all());
    for file in &files {
        fs::remove_file(file)?;
    }
    info!(file = %path.display(), files = files.len(), rows, "Parquet compaction");
    Ok(())
}

/// Returns the number of rows, or None if interrupted.
fn write(
    part: &Path,
    files: &[PathBuf],
    stop: &AtomicBool,
) -> io::Result<Option<i64>> {
    let mut writer = ArrowWriter::try_new(
        File::create(part)?,
        schema(),
        Some(properties()),
    )?;
    let identities: Vec<_> = files
        .iter()
        .map(|f| identity(f))
        .collect::<Result<_, _>>()?;
    writer.append_key_value_metadata(KeyValue::new(
        SOURCES.to_string(),
        identities.join(","),
    ));
    let mut expected = 0;
    for file in files {
        let reader = reader(file)?;
        expected += reader.metadata().file_metadata().num_rows();
        for batch in reader.with_batch_size(BATCH_ROWS).build()? {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            writer.write(&batch.map_err(io::Error::other)?)?;
        }
    }
    writer.into_inner()?.sync_all()?;

    // The sources are about to be deleted
    let rows = reader(part)?.metadata().file_metadata().num_rows();
    if rows != expected {
        return Err(io::Error::other(format!(
            "{rows} rows written instead of {expected}"
        )));
    }
    Ok(Some(rows))
}
