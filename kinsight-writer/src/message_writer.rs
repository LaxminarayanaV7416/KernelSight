use crate::Writer;
use arrow_schema::FieldRef;
use kinsight_common::{Config, ProcParserError, Result};
use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};
use serde::{Serialize, de::DeserializeOwned};
use serde_arrow::schema::{SchemaLike, TracingOptions};
use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::mpsc::{channel, sync_channel};
use std::sync::{Arc, RwLock};
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

const BATCH_ROWS: usize = 8_192;
const MAX_BATCH_AGE: Duration = Duration::from_secs(300);
const RECEIVE_TICK: Duration = Duration::from_millis(1000);

fn start_parquet_writer<T>(
    receiver: Receiver<Arc<RwLock<T>>>,
    signaller: Arc<AtomicBool>,
    directory: PathBuf,
) -> Result<JoinHandle<()>>
where
    T: Default + Serialize + DeserializeOwned + Send + Sync + 'static,
{
    std::fs::create_dir_all(&directory).map_err(ProcParserError::unknown)?;

    let fields = Vec::<FieldRef>::from_type::<T>(TracingOptions::default().map_as_struct(false))
        .map_err(ProcParserError::unknown)?;

    thread::Builder::new()
        .name("KinsightParquetIngest".into())
        .spawn(move || {
            let result = thread::scope(|scope| -> Result<()> {
                let (ready_tx, ready_rx) = sync_channel::<Vec<T>>(1);
                let (spare_tx, spare_rx) = channel::<Vec<T>>();

                let stopped =
                    || ProcParserError::unknown(io::Error::other("Parquet worker stopped"));

                // These are the only two row buffers. The recycle channel
                // cannot grow beyond the number of buffers we created.
                spare_tx
                    .send(Vec::with_capacity(BATCH_ROWS))
                    .map_err(|_| stopped())?;
                let mut active = Vec::with_capacity(BATCH_ROWS);

                let worker = thread::Builder::new()
                    .name("KinsightParquetEncode".into())
                    .spawn_scoped(scope, move || -> Result<()> {
                        while let Ok(mut rows) = ready_rx.recv() {
                            write_parquet_part(&directory, &fields, &rows)?;
                            rows.clear();
                            let _ = spare_tx.send(rows);
                        }
                        Ok(())
                    })
                    .map_err(ProcParserError::unknown)?;

                let ingest = (|| -> Result<()> {
                    let handoff = |active: &mut Vec<T>| -> Result<()> {
                        ready_tx
                            .send(std::mem::take(active))
                            .map_err(|_| stopped())?;
                        *active = spare_rx.recv().map_err(|_| stopped())?;
                        Ok(())
                    };

                    let mut first_row: Option<Instant> = None;

                    while !signaller.load(Ordering::Acquire) {
                        match receiver.recv_timeout(RECEIVE_TICK) {
                            Ok(slot) => {
                                if let Some(row) = take_pooled_row(slot) {
                                    first_row.get_or_insert_with(Instant::now);
                                    active.push(row);
                                }
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }

                        if active.len() == BATCH_ROWS
                            || first_row.is_some_and(|t| t.elapsed() >= MAX_BATCH_AGE)
                        {
                            handoff(&mut active)?;
                            first_row = None;
                        }
                    }

                    // Drain records already available at shutdown.
                    for slot in receiver.try_iter() {
                        if let Some(row) = take_pooled_row(slot) {
                            active.push(row);
                            if active.len() == BATCH_ROWS {
                                handoff(&mut active)?;
                            }
                        }
                    }

                    if !active.is_empty() {
                        ready_tx
                            .send(std::mem::take(&mut active))
                            .map_err(|_| stopped())?;
                    }
                    Ok(())
                })();

                drop(ready_tx);
                let encoded = worker.join().map_err(|_| {
                    ProcParserError::unknown(io::Error::other("Parquet worker panicked"))
                })?;

                // Report the actual encoding or disk error before a
                // secondary channel-disconnected error.
                encoded.and(ingest)
            });

            if let Err(error) = result {
                eprintln!("[PARQUET] {error}");
            }
        })
        .map_err(ProcParserError::unknown)
}

fn take_pooled_row<T: Default>(slot: Arc<RwLock<T>>) -> Option<T> {
    let mut row = T::default();
    {
        let mut guard = slot.write().ok()?;
        std::mem::swap(&mut *guard, &mut row);
    }
    Some(row)
}

fn write_parquet_part<T: Serialize>(
    directory: &Path,
    fields: &[FieldRef],
    rows: &[T],
) -> Result<()> {
    let batch = serde_arrow::to_record_batch(fields, &rows).map_err(ProcParserError::unknown)?;

    let mut temporary = tempfile::Builder::new()
        .prefix("part-")
        .suffix(".tmp")
        .tempfile_in(directory)
        .map_err(ProcParserError::unknown)?;
    let destination = temporary.path().with_extension("parquet");

    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();

    let mut writer =
        ArrowWriter::try_new(temporary.as_file_mut(), batch.schema(), Some(properties))
            .map_err(ProcParserError::unknown)?;

    writer.write(&batch).map_err(ProcParserError::unknown)?;
    writer.close().map_err(ProcParserError::unknown)?;

    temporary
        .persist_noclobber(destination)
        .map_err(ProcParserError::unknown)?;
    Ok(())
}

/// Starts a writer thread which consumes pooled messages from an MPSC
/// receiver.
///
/// The concrete writer backend is selected from `config.writer_type`.
/// `ConsoleLog` therefore becomes the active backend when the configuration
/// contains `WriterType::ConsoleLog`.
///
/// The thread exits when all channel senders have been dropped.
pub fn start_message_writer<T>(
    receiver: Receiver<Arc<RwLock<T>>>,
    config: &Config,
    signaller: Arc<AtomicBool>,
    file_slug: Option<&str>,
) -> Result<JoinHandle<()>>
where
    T: Debug + Default + Serialize + DeserializeOwned + Send + Sync + 'static,
{
    if let kinsight_common::WriterType::Parquet { path } = &config.writer_type {
        let stream = file_slug
            .and_then(|slug| std::path::Path::new(slug).file_stem())
            .unwrap_or_else(|| std::ffi::OsStr::new("metrics"));

        return start_parquet_writer(receiver, signaller, path.join(stream));
    }

    // Construct the writer before spawning the thread so configuration and
    // file-opening failures can be returned synchronously to the caller.
    let mut writer = Writer::new(config.writer_type.clone(), file_slug)?;

    let thread_handle = thread::Builder::new()
        .name("KinsightMessageWriterThread".to_string())
        .spawn(move || {
            // Receiver::iter blocks without consuming CPU and terminates when
            // every Sender for this channel has been dropped.
            while !signaller.load(Ordering::Acquire) {
                let message = match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(message) => message,

                    Err(RecvTimeoutError::Timeout) => {
                        continue;
                    }

                    Err(RecvTimeoutError::Disconnected) => {
                        break;
                    }
                };

                let guard = match message.read() {
                    Ok(guard) => guard,
                    Err(error) => {
                        eprintln!("[WRITER] Dropping poisoned message: {error}");
                        continue;
                    }
                };

                if let Err(error) = writer.write(&*guard) {
                    eprintln!("[WRITER] Failed to write message: {error}");
                    break;
                }
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!(
                "KinsightMessageWriterThread failed: {error}"
            ))
        })?;

    Ok(thread_handle)
}
