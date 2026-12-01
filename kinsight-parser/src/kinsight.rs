use super::procfs_parser::procfs_metrics_collector;
use super::procfs_pid_parser::PidsProcFS;
use super::sensors::procfs_scrapper_sensor;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::config::{Config, ProcFSConfigTrait};
use kinsight_writer::CpuPIDMetrics;
use kinsight_writer::MessagePool;
use kinsight_writer::PIDActions;
use kinsight_writer::initiate_generic_mpsc_channel;
use kinsight_writer::initiate_mpsc_channel;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

fn pids_orchestrator(
    signaller: Arc<AtomicBool>,
    config: &LazyLock<Box<Config>>,
    receiver: Receiver<PIDActions>,
    transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
) -> Result<Vec<JoinHandle<()>>> {
    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    let stat_filter = Box::new(config.procfs.pid.stat.get_hashmap());
    let status_filter = Box::new(config.procfs.pid.status.get_field_string_to_struct_ids());
    let schedstat_filter = Box::new(config.procfs.pid.schedstat.get_hashmap());
    let global_heart_beat = config.heart_beat;
    let message_pool: MessagePool<CpuPIDMetrics> = MessagePool::new(10);
    let thread_builder = thread::Builder::new().name("ProcFSPidsSensorThread".to_string());
    let pids = Arc::new(PidsProcFS::new());
    let sensor_signaller = Arc::clone(&signaller);
    let clone_pids = Arc::clone(&pids);
    let thread_sensor = thread_builder
        .spawn(move || {
            while !sensor_signaller.load(Ordering::Relaxed) {
                match receiver.recv_timeout(Duration::from_secs(1)) {
                    Ok(data) => match data {
                        PIDActions::Add(pid) => {
                            clone_pids.add(pid);
                        }
                        PIDActions::Remove(pid) => {
                            clone_pids.remove(pid);
                        }
                    },
                    Err(RecvTimeoutError::Timeout) => {
                        // Normal: no message arrived during this interval.
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        break;
                    }
                }
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!("ProcFSPidsSensorThread failed: {error}"))
        })?;
    threads.push(thread_sensor);
    let thread_builder = thread::Builder::new().name("ProcFSPidsWriterThread".to_string());
    let thread_writer = thread_builder
        .spawn(move || {
            while !signaller.load(Ordering::Relaxed) {
                pids.broadcast_metrics(
                    &message_pool,
                    &transmitter,
                    &stat_filter,
                    &status_filter,
                    &schedstat_filter,
                );
                thread::sleep(Duration::from_millis(global_heart_beat));
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!("ProcFSPidsWriterThread failed: {error}"))
        })?;
    threads.push(thread_writer);
    Ok(threads)
}

pub fn kinsight_initializer(
    signaller: Arc<AtomicBool>,
    config: &LazyLock<Box<Config>>,
) -> Result<Vec<JoinHandle<()>>> {
    //TODO I need to send the transmitter such that it can transmit
    // the mesages to the writer

    // load the root scrapper, it doesnt need any of the events
    // these root scrapper have /proc/stat, /proc/meminfo, ....
    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    let root_thread = procfs_metrics_collector(Arc::clone(&signaller), config)?;
    threads.push(root_thread);

    // now start the sensor, before that create a MPSC channel and pass that to send events
    let (transmitter_pids, receiver_pids): (Sender<PIDActions>, Receiver<PIDActions>) =
        initiate_generic_mpsc_channel::<PIDActions>();
    let sensors_thread = procfs_scrapper_sensor(
        transmitter_pids.clone(),
        config.heart_beat,
        Arc::clone(&signaller),
    )?;
    threads.push(sensors_thread);

    // PIDs orchestrator
    let (transmit_cpu_pids_writer, reciever_cpu_pids_writer): (
        Sender<Arc<RwLock<CpuPIDMetrics>>>,
        Receiver<Arc<RwLock<CpuPIDMetrics>>>,
    ) = initiate_mpsc_channel::<CpuPIDMetrics>();
    let pid_threads = pids_orchestrator(
        Arc::clone(&signaller),
        &config,
        receiver_pids,
        transmit_cpu_pids_writer,
    )?;
    threads.extend(pid_threads);
    Ok(threads)
}
