use super::kinsight_utils::PROCFS_ROOT_PARSER_THREAD_NAME;
use super::utils::calcualte_diff_delta;
use super::utils::get_cpu_usage;
use kinsight_common::KinsightDataParserTrait;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::monotonic;
use kinsight_common::procfs_constants::{
    PROC_LOADAVG_FILE_PATH, PROC_MEMINFO_FILE_PATH, PROC_NET_DEV_FILE_PATH,
    PROC_PRESSURE_CPU_FILE_PATH, PROC_PRESSURE_MEMORY_FILE_PATH, PROC_STAT_FILE_PATH,
    PROC_VMSTAT_FILE_PATH,
};
use kinsight_proc_parser::ProcFSLoadAvgReader;
use kinsight_proc_parser::ProcFSMemInfoReader;
use kinsight_proc_parser::ProcFSNetDevReader;
use kinsight_proc_parser::ProcFSStatReader;
use kinsight_proc_parser::ProcFSVmStatReader;
use kinsight_proc_parser::ProcProcessGeneralReader;
use kinsight_writer::MessagePool;
use kinsight_writer::NetworkMetrics;
use kinsight_writer::SystemWideMetrics;
use std::cell::RefCell;
use std::mem::swap;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

/*
 * Lets get some calculations laid down
 * System Wide CPU and Scheduler metrics
 * *************************************
 * CPU Utilization per core and total from /proc/stat (Done)
 * User / System CPU time
 * ***** User seconds - /proc/stat cpu.user + cpu.nice / cpu hz
 * ***** System seconds - /proc/stat cpu.system / cpu hz
 * IO Wait time /proc/stat - iowait/ cpu hz
 * CPU Steal
 * Runnable thread count - /proc/stat procs_running
 * I/O-blocked task count - /proc/stat procs_blocked
 */

pub fn procfs_metrics_collector(
    signaller: Arc<AtomicBool>, // dont clone we already cloned this sent it over here
    transmitter: Sender<Arc<RwLock<SystemWideMetrics>>>,
    pool_size: u64,
) -> Result<JoinHandle<()>> {
    let thread_builder = thread::Builder::new().name(PROCFS_ROOT_PARSER_THREAD_NAME.to_string());
    let global_heart_rate: u64 = 1000;
    // this doesnt contain any hashmap for the pid tracking

    // we are wrapping the readers in refcell because of the
    // interior mutability features which is most useful
    // since we are actually get mutable borrow when we are reading
    // file path we are passing here.
    let proc_stat_reader: RefCell<ProcFSStatReader> =
        RefCell::new(ProcFSStatReader::new(&PROC_STAT_FILE_PATH)?);
    let proc_meminfo_reader: RefCell<ProcFSMemInfoReader> =
        RefCell::new(ProcFSMemInfoReader::new(&PROC_MEMINFO_FILE_PATH)?);
    let proc_loadavg_reader: RefCell<ProcFSLoadAvgReader> =
        RefCell::new(ProcFSLoadAvgReader::new(&PROC_LOADAVG_FILE_PATH)?);
    let proc_vmstat_reader: RefCell<ProcFSVmStatReader> =
        RefCell::new(ProcFSVmStatReader::new(&PROC_VMSTAT_FILE_PATH)?);
    let proc_pressure_cpu_reader: RefCell<ProcProcessGeneralReader> =
        RefCell::new(ProcProcessGeneralReader::new(&PROC_PRESSURE_CPU_FILE_PATH)?);
    let proc_pressure_memory_reader: RefCell<ProcProcessGeneralReader> = RefCell::new(
        ProcProcessGeneralReader::new(&PROC_PRESSURE_MEMORY_FILE_PATH)?,
    );
    let proc_net_dev_reader: RefCell<ProcFSNetDevReader> =
        RefCell::new(ProcFSNetDevReader::new(&PROC_NET_DEV_FILE_PATH)?);
    // TODO: for now capacity is hardcoded
    let system_metrics_msg_pool: MessagePool<SystemWideMetrics> =
        MessagePool::new(pool_size as usize);
    let mut previous_time = monotonic();
    let thread_handler = thread_builder
        .spawn(move || {
            let mut has_previous_sample = false;

            while !signaller.load(Ordering::Relaxed) {
                let Some(slot) = system_metrics_msg_pool.acquire() else {
                    // Do not spin at 100% CPU when the consumer owns every slot.
                    thread::sleep(Duration::from_millis(global_heart_rate));
                    continue;
                };

                let current_time = monotonic();
                let elapsed = (current_time - previous_time).max(0.0);

                // Populate the slot while holding its write guard. The guard must
                // be dropped before the Arc is sent to the consumer.
                let should_send = match slot.write() {
                    Ok(mut system_wide_metrics) => {
                        let stat_read_status = {
                            let mut reader = proc_stat_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let meminfo_read_status = {
                            let mut reader = proc_meminfo_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let loadavg_read_status = {
                            let mut reader = proc_loadavg_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let vmstat_read_status = {
                            let mut reader = proc_vmstat_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let pressure_cpu_read_status = {
                            let mut reader = proc_pressure_cpu_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let pressure_memory_read_status = {
                            let mut reader = proc_pressure_memory_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let net_dev_read_status = {
                            let mut reader = proc_net_dev_reader.borrow_mut();
                            reader.read_and_parse()
                        };

                        let all_reads_succeeded = stat_read_status
                            && meminfo_read_status
                            && loadavg_read_status
                            && vmstat_read_status
                            && pressure_cpu_read_status
                            && pressure_memory_read_status
                            && net_dev_read_status;

                        if !all_reads_succeeded {
                            // Do not publish a partially refreshed pooled message;
                            // it could contain data from a previous use of the slot.
                            false
                        } else if !has_previous_sample {
                            // All delta-based readers now have an initial sample.
                            // Do not publish rates based on their default values.
                            has_previous_sample = true;
                            previous_time = current_time;
                            false
                        } else if elapsed <= 0.0 {
                            false
                        } else {
                            system_wide_metrics.time = current_time;
                            system_wide_metrics.time_delta = elapsed;

                            // -------------------------------------------------
                            // /proc/stat and CPU pressure
                            // -------------------------------------------------
                            {
                                let stat_reader = proc_stat_reader.borrow();
                                let pressure_reader = proc_pressure_cpu_reader.borrow();

                                let current = stat_reader.values();
                                let previous = stat_reader.prev_values();

                                let pressure_current = pressure_reader.values();
                                let pressure_previous = pressure_reader.prev_values();

                                let stalled_microseconds = pressure_current
                                    .some_total
                                    .saturating_sub(pressure_previous.some_total);

                                system_wide_metrics.cpu_metrics.cpu_pressure =
                                    100.0 * stalled_microseconds as f64 / (elapsed * 1_000_000.0);

                                system_wide_metrics.cpu_metrics.ctxt_per_time_delta =
                                    calcualte_diff_delta(current.ctxt, previous.ctxt, elapsed);

                                system_wide_metrics.cpu_metrics.total_ctxt = current.ctxt;

                                system_wide_metrics.cpu_metrics.processes_running =
                                    current.processes_running;

                                system_wide_metrics.cpu_metrics.io_blocked_task_count =
                                    current.processes_blocked;

                                system_wide_metrics.cpu_metrics.softirq_time_delta =
                                    calcualte_diff_delta(
                                        current.softirq,
                                        previous.softirq,
                                        elapsed,
                                    );

                                system_wide_metrics.cpu_metrics.cpu_utilization_percentage =
                                    get_cpu_usage(&current.cpu, &previous.cpu).unwrap_or(0.0);

                                let per_core = &mut system_wide_metrics
                                    .cpu_metrics
                                    .cpu_core_utilization_per_core;

                                per_core.clear();
                                per_core.reserve(
                                    current.cpu_cores.len().saturating_sub(per_core.capacity()),
                                );

                                for (current_cpu, previous_cpu) in
                                    current.cpu_cores.iter().zip(&previous.cpu_cores)
                                {
                                    per_core.push(
                                        get_cpu_usage(current_cpu, previous_cpu).unwrap_or(0.0),
                                    );
                                }
                            }

                            // -------------------------------------------------
                            // /proc/loadavg
                            // -------------------------------------------------
                            {
                                let reader = proc_loadavg_reader.borrow();
                                let values = reader.values();

                                system_wide_metrics.cpu_metrics.total_thread_count =
                                    values.num_total;

                                system_wide_metrics.cpu_metrics.total_thread_running =
                                    values.num_runnable;
                            }

                            // -------------------------------------------------
                            // /proc/meminfo
                            // -------------------------------------------------
                            {
                                let reader = proc_meminfo_reader.borrow();
                                let values = reader.values();
                                let metrics = &mut system_wide_metrics.memory_metrics;

                                metrics.total_ram = values.mem_total;
                                metrics.available_ram = values.mem_available;
                                metrics.ram_used =
                                    values.mem_total.saturating_sub(values.mem_available);

                                metrics.ram_usage_percentage = if values.mem_total > 0 {
                                    100.0 * metrics.ram_used as f64 / values.mem_total as f64
                                } else {
                                    0.0
                                };

                                metrics.free_ram = values.mem_free;
                                metrics.page_cache = values.mem_cached;
                                metrics.buffer = values.mem_buffers;
                                metrics.anonymous_memory = values.mem_anon_pages;
                                metrics.shared_memory = values.mem_shmem;
                                metrics.slab_memory = values.mem_slab;
                                metrics.reclaimable_slab = values.mem_s_reclaimable;
                                metrics.unreclaimable_slab = values.mem_s_unreclaim;
                                metrics.kernel_stack = values.mem_kernel_stack;
                                metrics.page_tables = values.mem_page_tables;
                                metrics.swap_used =
                                    values.mem_swap_total.saturating_sub(values.mem_swap_free);
                            }

                            // -------------------------------------------------
                            // /proc/vmstat
                            // -------------------------------------------------
                            {
                                let reader = proc_vmstat_reader.borrow();
                                let current = reader.values();
                                let previous = reader.prev_values();
                                let metrics = &mut system_wide_metrics.memory_metrics;

                                metrics.page_fault_time_delta =
                                    current.pgfault.saturating_sub(previous.pgfault) as f64
                                        / elapsed;

                                metrics.page_major_fault_time_delta =
                                    current.pgmajfault.saturating_sub(previous.pgmajfault) as f64
                                        / elapsed;

                                metrics.oom_kill_time_delta =
                                    current.oom_kill.saturating_sub(previous.oom_kill) as f64
                                        / elapsed;
                            }

                            // -------------------------------------------------
                            // Memory pressure
                            // -------------------------------------------------
                            {
                                let reader = proc_pressure_memory_reader.borrow();

                                let current = reader.values();
                                let previous = reader.prev_values();

                                let stalled_microseconds =
                                    current.some_total.saturating_sub(previous.some_total);

                                system_wide_metrics.memory_metrics.memory_pressure =
                                    100.0 * stalled_microseconds as f64 / (elapsed * 1_000_000.0);
                            }

                            // -------------------------------------------------
                            // /proc/net/dev
                            // -------------------------------------------------
                            {
                                let reader = proc_net_dev_reader.borrow();
                                let current = reader.values();
                                let previous = reader.prev_values();

                                // Remove interfaces that disappeared since this
                                // pool slot was last used.
                                system_wide_metrics
                                    .network_metrics
                                    .retain(|name, _| current.interfaces.contains_key(name));

                                for (name, current_interface) in &current.interfaces {
                                    let metrics = system_wide_metrics
                                        .network_metrics
                                        .entry(name.clone())
                                        .or_insert_with(NetworkMetrics::default);

                                    metrics.total_download_bytes =
                                        current_interface.total_download_bytes;

                                    metrics.total_donwload_packets =
                                        current_interface.total_donwload_packets;

                                    metrics.bad_packets_downloaded =
                                        current_interface.bad_packets_downloaded;

                                    metrics.recieved_packets_dropped =
                                        current_interface.recieved_packets_dropped;

                                    metrics.total_upload_bytes =
                                        current_interface.total_upload_bytes;

                                    metrics.total_upload_packets =
                                        current_interface.total_upload_packets;

                                    metrics.bad_packets_uploaded =
                                        current_interface.bad_packets_uploaded;

                                    metrics.sent_packets_dropped =
                                        current_interface.sent_packets_dropped;

                                    if let Some(previous_interface) = previous.interfaces.get(name)
                                    {
                                        metrics.rate_download_bytes = current_interface
                                            .total_download_bytes
                                            .saturating_sub(previous_interface.total_download_bytes)
                                            as f64
                                            / elapsed;

                                        metrics.rate_upload_bytes = current_interface
                                            .total_upload_bytes
                                            .saturating_sub(previous_interface.total_upload_bytes)
                                            as f64
                                            / elapsed;

                                        metrics.rate_donwload_packets = current_interface
                                            .total_donwload_packets
                                            .saturating_sub(
                                                previous_interface.total_donwload_packets,
                                            )
                                            as f64
                                            / elapsed;

                                        metrics.rate_upload_packets = current_interface
                                            .total_upload_packets
                                            .saturating_sub(previous_interface.total_upload_packets)
                                            as f64
                                            / elapsed;
                                    } else {
                                        // A newly appearing interface has no
                                        // baseline for rate calculation.
                                        metrics.rate_download_bytes = 0.0;
                                        metrics.rate_upload_bytes = 0.0;
                                        metrics.rate_donwload_packets = 0.0;
                                        metrics.rate_upload_packets = 0.0;
                                    }
                                }
                            }

                            previous_time = current_time;
                            true
                        }
                    }

                    Err(error) => {
                        eprintln!("System metrics pool lock is poisoned: {error}");
                        false
                    }
                };

                // The write guard from slot.write() has been dropped before this
                // send. The consumer can now acquire its read lock.
                if should_send && transmitter.send(slot).is_err() {
                    // The writer has stopped and the channel is disconnected.
                    break;
                }

                thread::sleep(Duration::from_millis(global_heart_rate));
            }
        })
        .map_err(|error| {
            ProcParserError::ThreadSpawningError(format!(
                "{PROCFS_ROOT_PARSER_THREAD_NAME} failed: {error}"
            ))
        })?;

    Ok(thread_handler)
}
