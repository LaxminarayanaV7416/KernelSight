use super::pidfs_sensor::procfs_scrapper_sensor;
use super::procfs_parser::procfs_metrics_collector;
use super::procfs_pid_parser::PidsProcFS;
use kinsight_common::Config;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_ebpf::netlink_events_loop;
use kinsight_writer::CpuPIDMetrics;
use kinsight_writer::MessagePool;
use kinsight_writer::PIDActions;
use kinsight_writer::SystemWideMetrics;
use kinsight_writer::initiate_generic_mpsc_channel;
use kinsight_writer::initiate_mpsc_channel;
use kinsight_writer::start_message_writer;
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
    let global_heart_beat = config.polling_rate;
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
                        PIDActions::Update(pid) => {
                            clone_pids.update(pid);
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
                pids.broadcast_metrics(&message_pool, &transmitter);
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
    // load the root scrapper, it doesnt need any of the events
    // these root scrapper have /proc/stat, /proc/meminfo, ....
    let mut threads: Vec<JoinHandle<()>> = Vec::new();

    //TODO I need to send the transmitter such that it can transmit
    // the mesages to the writer
    let (transmitter_system_wide, receiver_system_wide) =
        initiate_mpsc_channel::<SystemWideMetrics>();
    let writer_thread_system_wide = start_message_writer(receiver_system_wide, config)?;
    threads.push(writer_thread_system_wide);

    // system wide metrics collector will broadcast messges from the collector
    let root_thread = procfs_metrics_collector(
        Arc::clone(&signaller),
        transmitter_system_wide.clone(),
        config.message_pool,
    )?;
    threads.push(root_thread);

    // now start the sensor, before that create a MPSC channel and pass that to send events
    let (transmitter_pids, receiver_pids): (Sender<PIDActions>, Receiver<PIDActions>) =
        initiate_generic_mpsc_channel::<PIDActions>();
    match netlink_events_loop(Arc::clone(&signaller), &transmitter_pids.clone()) {
        Ok(netlink_thread) => {
            println!("Netlink Events are enabled.");
            threads.push(netlink_thread);
        }
        Err(_) => println!(
            "NetLink events are disabled, we will only use the proc scans for any PID creation or destroyer events"
        ),
    };
    let sensors_thread = procfs_scrapper_sensor(
        transmitter_pids.clone(),
        config.polling_rate,
        Arc::clone(&signaller),
    )?;
    threads.push(sensors_thread);

    // PIDs orchestrator
    let (transmit_cpu_pids_writer, reciever_cpu_pids_writer): (
        Sender<Arc<RwLock<CpuPIDMetrics>>>,
        Receiver<Arc<RwLock<CpuPIDMetrics>>>,
    ) = initiate_mpsc_channel::<CpuPIDMetrics>();
    // pids writer thread
    let pid_writer_thread = start_message_writer(reciever_cpu_pids_writer, config)?;
    threads.push(pid_writer_thread);

    let pid_threads = pids_orchestrator(
        Arc::clone(&signaller),
        &config,
        receiver_pids,
        transmit_cpu_pids_writer,
    )?;
    threads.extend(pid_threads);
    Ok(threads)
}
