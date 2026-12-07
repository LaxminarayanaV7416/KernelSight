use super::kinsight_utils::KinsightHashBuild;
use kinsight_common::KinsightDataParserTrait;
use kinsight_common::Result;
use kinsight_common::monotonic;
use kinsight_common::procfs_constants::{
    PROC_FS_ROOT_PATH, PROC_PID_STAT_FILE_SLUG, PROC_PID_STATUS_FILE_SLUG, PROC_SCHEDSTAT_FILE_SLUG,
};
use kinsight_proc_pid_parser::ProcFSPIDSchedStatReader;
use kinsight_proc_pid_parser::ProcFSPIDStatReader;
use kinsight_proc_pid_parser::ProcFSPIDStatusReader;
use kinsight_proc_pid_parser::parse_procfs_pid_cgroup;
use kinsight_proc_pid_parser::parse_procfs_pid_cmdline;
use kinsight_proc_pid_parser::parse_procfs_pid_comm;
use kinsight_writer::CgroupActions;
use kinsight_writer::CpuPIDMetrics;
use kinsight_writer::MessagePool;
use papaya::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::mpsc::Sender;

#[derive(Debug)]
pub struct PidReaders {
    stat: Mutex<ProcFSPIDStatReader>,
    status: Mutex<ProcFSPIDStatusReader>,
    schedstat: Mutex<ProcFSPIDSchedStatReader>,
    cmdline: Mutex<String>,
    comm: Mutex<String>,
    cgroup: Mutex<String>,
    previous_timestamp: Mutex<f64>,
}

impl PidReaders {
    fn new(pid: u64, transmitter_cgroups: &Sender<CgroupActions>) -> Result<Self> {
        let pid_root = Path::new(PROC_FS_ROOT_PATH).join(pid.to_string());
        let pid_stat_path = pid_root.join(PROC_PID_STAT_FILE_SLUG);
        let pid_status_path = pid_root.join(PROC_PID_STATUS_FILE_SLUG);
        let pid_schedstat_path = pid_root.join(PROC_SCHEDSTAT_FILE_SLUG);
        let stat_reader = Mutex::new(ProcFSPIDStatReader::new(&pid_stat_path)?);
        let status_reader = Mutex::new(ProcFSPIDStatusReader::new(&pid_status_path)?);
        let schedstat_reader = Mutex::new(ProcFSPIDSchedStatReader::new(&pid_schedstat_path)?);
        let cgroup = parse_procfs_pid_cgroup(pid)?;
        let cgroup_message = cgroup.trim_end();
        match cgroup_message.get(4..) {
            Some(cgroup_msg) => {
                let msg = CgroupActions::Add(cgroup_msg.to_owned());
                transmitter_cgroups.send(msg).is_err();
            }
            None => (),
        }

        Ok(Self {
            stat: stat_reader,
            status: status_reader,
            schedstat: schedstat_reader,
            cmdline: Mutex::new(parse_procfs_pid_cmdline(pid)?),
            comm: Mutex::new(parse_procfs_pid_comm(pid)?),
            cgroup: Mutex::new(cgroup_message.to_owned()),
            previous_timestamp: Mutex::new(monotonic()),
        })
    }
}

fn update_static_files(value: &PidReaders, pid: u64) -> bool {
    // Perform file I/O before taking the write lock. This prevents metric
    // gathering from being blocked while procfs files are being read.
    let Ok(mut cmdline) = value.cmdline.lock() else {
        return false;
    };
    let Ok(mut comm) = value.comm.lock() else {
        return false;
    };
    let Ok(mut cgroup) = value.cgroup.lock() else {
        return false;
    };
    *cmdline = parse_procfs_pid_cmdline(pid).unwrap_or(cmdline.clone());
    *comm = parse_procfs_pid_comm(pid).unwrap_or(comm.clone());
    *cgroup = parse_procfs_pid_cgroup(pid).unwrap_or(cgroup.clone());
    true
}

// the below struct doesnt give any reference back
// its self contained, so we cannot distribute it safely
#[derive(Debug, Default)]
pub struct PidsProcFS {
    pub pids: HashMap<u64, PidReaders, KinsightHashBuild>,
}

impl PidsProcFS {
    pub fn new() -> Self {
        Self {
            pids: HashMap::with_hasher(KinsightHashBuild::default()),
        }
    }

    pub fn add(&self, pid: u64, transmitter_cgroups: &Sender<CgroupActions>) -> bool {
        let pinned = self.pids.pin();
        if pinned.contains_key(&pid) {
            return true;
        }
        let reader = match PidReaders::new(pid, transmitter_cgroups) {
            Ok(reader) => reader,
            Err(_) => return false,
        };
        pinned.insert(pid, reader);
        true
    }

    pub fn remove(&self, pid: u64) -> bool {
        let pinned = self.pids.pin();
        match pinned.remove(&pid) {
            Some(_) => true,
            None => false,
        }
    }

    pub fn update(&self, pid: u64) -> bool {
        let pinned = self.pids.pin();

        let Some(pid_reader) = pinned.get(&pid) else {
            return false;
        };

        update_static_files(pid_reader, pid)
    }

    pub fn broadcast_metrics(
        &self,
        message_pool: &MessagePool<CpuPIDMetrics>,
        transmitter: &Sender<Arc<RwLock<CpuPIDMetrics>>>,
    ) {
        let mut pids_to_remove = Vec::new();
        {
            let pinned = self.pids.pin();
            for (pid, pid_reader) in pinned.iter() {
                let Some(slot) = message_pool.acquire() else {
                    // Every pool slot is still held by the consumer or queued in
                    // the channel. This sample is dropped.
                    continue;
                };
                let populated = match slot.write() {
                    Ok(mut message) => self.gather_pid_metrics(pid_reader, &mut message),
                    Err(_) => false,
                };
                if !populated {
                    pids_to_remove.push(*pid);
                    continue;
                }
                // The write guard was dropped at the end of the match above.
                // The consumer now temporarily owns the second Arc reference.
                transmitter.send(slot).is_err();
            }
        }
        for pid in pids_to_remove {
            self.remove(pid);
        }
    }

    pub fn gather_pid_metrics(&self, pid_reader: &PidReaders, message: &mut CpuPIDMetrics) -> bool {
        let stat_read_status = {
            let Ok(mut reader) = pid_reader.stat.lock() else {
                return false;
            };
            reader.read_and_parse()
        };
        if !stat_read_status {
            return false;
        }
        let status_read_status = {
            let Ok(mut reader) = pid_reader.status.lock() else {
                return false;
            };
            reader.read_and_parse()
        };
        if !status_read_status {
            return false;
        }
        let schedstat_read_status = {
            let Ok(mut reader) = pid_reader.schedstat.lock() else {
                return false;
            };
            reader.read_and_parse()
        };
        if !schedstat_read_status {
            return false;
        }
        let current_time = monotonic();
        let previous_time = {
            let Ok(mut previous_timestamp) = pid_reader.previous_timestamp.lock() else {
                return false;
            };
            let previous_time = *previous_timestamp;
            *previous_timestamp = current_time;
            previous_time
        };
        message.time = current_time;
        message.time_delta = (current_time - previous_time).max(0.0);
        {
            let Ok(stat_reader) = pid_reader.stat.lock() else {
                return false;
            };
            let values = stat_reader.values();
            message.pid = values.pid as u64;
            message.ppid = values.ppid as u64;
            message.process_state = values.state;
            message.user_cpu_time = values.utime;
            message.system_cpu_time = values.stime;
            message.total_cpu_time = message
                .user_cpu_time
                .saturating_add(message.system_cpu_time);
            message.num_threads = values.num_threads;
            message.minor_page_fault = values.minflt;
            message.major_page_fault = values.majflt;
            message.last_cpu_used = values.processor;
            message.scheduling_policy = values.policy;
            message.process_start_time = values.starttime;
        }
        {
            let Ok(status_reader) = pid_reader.status.lock() else {
                return false;
            };
            let values = status_reader.values();

            message.voluntary_ctxt = values.voluntary_ctxt_switches;
            message.non_voluntary_ctxt = values.nonvoluntary_ctxt_switches;
            message.total_program_size = values.vm_size;
            message.resident_set_size = values.vm_rss;
            message.shared_data = values.rss_file.saturating_add(values.rss_shmem);
            message.cpu_affinity = values.cpus_allowed_list;
        }
        {
            let Ok(schedstat_reader) = pid_reader.schedstat.lock() else {
                return false;
            };
            let values = schedstat_reader.values();

            message.scheduling_runtime = values.time_on_cpu;
            message.runqueue_wait_time = values.time_waiting;
            message.timeslices = values.timeslices_run_count;
        }
        for (cached, output) in [
            (&pid_reader.cmdline, &mut message.cmdline),
            (&pid_reader.comm, &mut message.comm),
            (&pid_reader.cgroup, &mut message.cgroup),
        ] {
            let Ok(value) = cached.lock() else {
                return false;
            };
            output.clone_from(&*value);
        }
        true
    }
}
