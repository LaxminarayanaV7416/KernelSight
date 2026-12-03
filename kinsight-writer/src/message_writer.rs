use crate::Writer;
use kinsight_common::{Config, ProcParserError, Result};
use std::fmt::Debug;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, RwLock};
use std::thread;
use std::thread::JoinHandle;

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
) -> Result<JoinHandle<()>>
where
    T: Debug + Send + Sync + 'static,
{
    // Construct the writer before spawning the thread so configuration and
    // file-opening failures can be returned synchronously to the caller.
    let mut writer = Writer::new(config.writer_type.clone())?;

    let thread_handle = thread::Builder::new()
        .name("KinsightMessageWriterThread".to_string())
        .spawn(move || {
            // Receiver::iter blocks without consuming CPU and terminates when
            // every Sender for this channel has been dropped.
            for message in receiver {
                let guard = match message.read() {
                    Ok(guard) => guard,

                    Err(error) => {
                        eprintln!(
                            "[WRITER] Dropping message because its lock is \
                             poisoned: {error}"
                        );
                        continue;
                    }
                };

                if let Err(error) = writer.write(&*guard) {
                    eprintln!("[WRITER] Failed to write message: {error}");
                    break;
                }

                // The read guard is dropped here. The received Arc is dropped
                // at the end of the iteration, returning this slot to the
                // MessagePool when its strong count reaches one.
            }

            if let Err(error) = writer.flush() {
                eprintln!("[WRITER] Failed to flush output: {error}");
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!(
                "KinsightMessageWriterThread failed: {error}"
            ))
        })?;

    Ok(thread_handle)
}
