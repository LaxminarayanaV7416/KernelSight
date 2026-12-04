use super::cgroupv2_parser::Cgroups;
use super::pidfs_sensor::procfs_scrapper_sensor;
use super::procfs_parser::procfs_metrics_collector;
use super::procfs_pid_parser::PidsProcFS;
use kinsight_common::Config;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_ebpf::TaskStatsListener;
use kinsight_ebpf::netlink_events_loop;
use kinsight_writer::CgroupActions;
use kinsight_writer::CgroupMetrics;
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
    transmitter_cgroups: Sender<CgroupActions>,
    transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
) -> Result<Vec<JoinHandle<()>>> {
    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    let global_heart_beat = config.polling_rate;
    let message_pool: MessagePool<CpuPIDMetrics> = MessagePool::new(config.message_pool as usize);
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
                            clone_pids.add(pid, &transmitter_cgroups);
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

fn cgroups_orchestrator(
    signaller: Arc<AtomicBool>,
    config: &LazyLock<Box<Config>>,
    receiver: Receiver<CgroupActions>,
    transmitter: Sender<Arc<RwLock<CgroupMetrics>>>,
) -> Result<Vec<JoinHandle<()>>> {
    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    let global_heart_beat = config.polling_rate;
    let message_pool: MessagePool<CgroupMetrics> = MessagePool::new(config.message_pool as usize);
    let thread_builder = thread::Builder::new().name("CgroupsSensorThread".to_string());
    let cgroups = Arc::new(Cgroups::new());
    let sensor_signaller = Arc::clone(&signaller);
    let cgroups_clone = Arc::clone(&cgroups);
    let thread_sensor = thread_builder
        .spawn(move || {
            while !sensor_signaller.load(Ordering::Relaxed) {
                match receiver.recv_timeout(Duration::from_secs(1)) {
                    Ok(data) => match data {
                        CgroupActions::Add(pid) => {
                            cgroups_clone.add(&pid);
                        }
                        CgroupActions::Update(pid) => {
                            cgroups_clone.remove(&pid);
                            cgroups_clone.add(&pid);
                        }
                        CgroupActions::Remove(pid) => {
                            cgroups_clone.remove(&pid);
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
            ProcParserError::ThreadSpawningError(format!("CgroupsSensorThread failed: {error}"))
        })?;
    threads.push(thread_sensor);
    let thread_builder = thread::Builder::new().name("CgroupsWriterThread".to_string());
    let thread_writer = thread_builder
        .spawn(move || {
            while !signaller.load(Ordering::Relaxed) {
                cgroups.broadcast_metrics(&message_pool, &transmitter);
                thread::sleep(Duration::from_millis(global_heart_beat));
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!("CgroupsWriterThread failed: {error}"))
        })?;
    threads.push(thread_writer);
    Ok(threads)
}

pub fn taskstats_orchestrator(
    signaller: Arc<AtomicBool>,
    config: &LazyLock<Box<Config>>,
    transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
) -> Result<JoinHandle<()>> {
    let message_pool: MessagePool<CpuPIDMetrics> = MessagePool::new(config.message_pool as usize);
    let listen =
        TaskStatsListener::new(Arc::clone(&signaller), &message_pool, transmitter.clone())?;
    listen.listen(Arc::clone(&signaller), message_pool, transmitter.clone())
}

pub fn kinsight_initializer(
    signaller: Arc<AtomicBool>,
    config: &LazyLock<Box<Config>>,
) -> Result<Vec<JoinHandle<()>>> {
    // load the root scrapper, it doesnt need any of the events
    // these root scrapper have /proc/stat, /proc/meminfo, ....
    let mut threads: Vec<JoinHandle<()>> = Vec::new();

    // define all the thread channels here
    let (transmitter_system_wide, receiver_system_wide): (
        Sender<Arc<RwLock<SystemWideMetrics>>>,
        Receiver<Arc<RwLock<SystemWideMetrics>>>,
    ) = initiate_mpsc_channel::<SystemWideMetrics>();
    let (transmitter_pids, receiver_pids): (Sender<PIDActions>, Receiver<PIDActions>) =
        initiate_generic_mpsc_channel::<PIDActions>();
    let (transmitter_cgroups, receiver_cgroups): (Sender<CgroupActions>, Receiver<CgroupActions>) =
        initiate_generic_mpsc_channel::<CgroupActions>();
    let (transmit_cpu_pids_writer, reciever_cpu_pids_writer): (
        Sender<Arc<RwLock<CpuPIDMetrics>>>,
        Receiver<Arc<RwLock<CpuPIDMetrics>>>,
    ) = initiate_mpsc_channel::<CpuPIDMetrics>();
    let (transmit_cgroup_writer, reciever_cgroup_writer): (
        Sender<Arc<RwLock<CgroupMetrics>>>,
        Receiver<Arc<RwLock<CgroupMetrics>>>,
    ) = initiate_mpsc_channel::<CgroupMetrics>();

    let writer_thread_system_wide = start_message_writer(
        receiver_system_wide,
        config,
        Arc::clone(&signaller),
        Some("system_wide.log"),
    )?;
    threads.push(writer_thread_system_wide);

    // system wide metrics collector will broadcast messges from the collector
    let root_thread = procfs_metrics_collector(
        Arc::clone(&signaller),
        transmitter_system_wide.clone(),
        config.message_pool,
    )?;
    threads.push(root_thread);

    // now start the sensor, before that create a MPSC channel and pass that to send events
    match netlink_events_loop(Arc::clone(&signaller), &transmitter_pids.clone()) {
        Ok(netlink_thread) => {
            println!("Netlink Events are enabled.");
            threads.push(netlink_thread);
        }
        Err(_) => println!(
            "NetLink events are disabled, we will only use the proc scans for any PID creation or destroyer events"
        ),
    };

    // start the taskstat
    match taskstats_orchestrator(
        Arc::clone(&signaller),
        config,
        transmit_cpu_pids_writer.clone(),
    ) {
        Ok(thread) => threads.push(thread),
        Err(error) => eprintln!("[TASKSTATS] Disabled: {error}"),
    };

    let sensors_thread = procfs_scrapper_sensor(
        transmitter_pids.clone(),
        config.polling_rate,
        Arc::clone(&signaller),
    )?;
    threads.push(sensors_thread);

    // pids writer thread
    let pid_writer_thread = start_message_writer(
        reciever_cpu_pids_writer,
        config,
        Arc::clone(&signaller),
        Some("pids.log"),
    )?;
    threads.push(pid_writer_thread);

    let pid_threads = pids_orchestrator(
        Arc::clone(&signaller),
        &config,
        receiver_pids,
        transmitter_cgroups,
        transmit_cpu_pids_writer,
    )?;
    threads.extend(pid_threads);

    // cgroups writer thread
    let cgroup_writer_thread = start_message_writer(
        reciever_cgroup_writer,
        config,
        Arc::clone(&signaller),
        Some("cgroups.log"),
    )?;
    threads.push(cgroup_writer_thread);

    let cgroups_threads = cgroups_orchestrator(
        Arc::clone(&signaller),
        &config,
        receiver_cgroups,
        transmit_cgroup_writer,
    )?;
    threads.extend(cgroups_threads);

    Ok(threads)
}
