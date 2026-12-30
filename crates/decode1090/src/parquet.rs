//! Conversion to a single Parquet file, with the same columns as jet1090.
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;

use ::parquet::arrow::ArrowWriter;
use rs1090::parquet::{properties, record_batch, schema, Row};
use rs1090::prelude::*;

const BATCH_ROWS: usize = 8192;

/// A Parquet file is not readable before its footer is written: messages go to
/// a `.part` file, which only replaces the output when it is complete.
pub struct ParquetFile {
    writer: ArrowWriter<File>,
    rows: Vec<Row>,
    part: PathBuf,
    path: PathBuf,
}

impl ParquetFile {
    pub fn create(path: &str) -> io::Result<Self> {
        let part = PathBuf::from(format!("{path}.part"));
        let writer = ArrowWriter::try_new(
            File::create(&part)?,
            schema(),
            Some(properties()),
        )?;
        Ok(Self {
            writer,
            rows: Vec::with_capacity(BATCH_ROWS),
            part,
            path: PathBuf::from(path),
        })
    }

    pub fn write(&mut self, msg: &TimedMessage) -> io::Result<()> {
        self.rows.push(Row::from(msg));
        if self.rows.len() >= BATCH_ROWS {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        let batch = record_batch(&self.rows).map_err(io::Error::other)?;
        self.writer.write(&batch)?;
        self.rows.clear();
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.flush()?;
        self.writer.into_inner()?.sync_all()?;
        fs::rename(self.part, self.path)
    }
}
