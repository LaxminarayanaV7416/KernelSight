use super::kinsight_utils::KinsightHashBuild;
use kinsight_cgroup_v2::CgroupFSV2CPUStatReader;
use kinsight_cgroup_v2::CgroupFSV2CgroupEventReader;
use kinsight_cgroup_v2::CgroupFSV2CgroupProcsReader;
use kinsight_cgroup_v2::CgroupFSV2MemoryCurrentReader;
use kinsight_cgroup_v2::CgroupFSV2MemoryEventReader;
use kinsight_cgroup_v2::CgroupFSV2MemoryPeakReader;
use kinsight_cgroup_v2::CgroupFSV2MemoryStatReader;
use kinsight_cgroup_v2::CgroupFSV2PidsCurrentReader;
use kinsight_cgroup_v2::CgroupFSV2PidsEventReader;
use kinsight_cgroup_v2::CgroupFSV2PidsPeakReader;
use kinsight_common::KinsightDataParserTrait;
use kinsight_common::Result;
use kinsight_common::cgroup_constants::{
    CGROUP_CPU_PRESSURE_FILE_SLUG, CGROUP_CPU_STAT_FILE_SLUG, CGROUP_EVENTS_FILE_SLUG,
    CGROUP_IO_PRESSURE_FILE_SLUG, CGROUP_MEMORY_CURRENT_FILE_SLUG, CGROUP_MEMORY_EVENTS_FILE_SLUG,
    CGROUP_MEMORY_PEAK_FILE_SLUG, CGROUP_MEMORY_PRESSURE_FILE_SLUG, CGROUP_MEMORY_STAT_FILE_SLUG,
    CGROUP_PIDS_CURRENT_FILE_SLUG, CGROUP_PIDS_EVENTS_FILE_SLUG, CGROUP_PIDS_PEAK_FILE_SLUG,
    CGROUP_PROCS_FILE_SLUG, CGROUP_V2_MOUNT_PATH,
};
use kinsight_proc_parser::ProcProcessGeneralReader;
use kinsight_writer::CgroupMetrics;
use kinsight_writer::MessagePool;
use papaya::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::mpsc::Sender;

pub struct CgroupReader {
    pub cgroup_events: Mutex<CgroupFSV2CgroupEventReader>,
    pub cgroup_procs: Mutex<CgroupFSV2CgroupProcsReader>,
    pub cpu_pressure: Mutex<ProcProcessGeneralReader>,
    pub cpu_stat: Mutex<CgroupFSV2CPUStatReader>,
    pub io_pressure: Mutex<ProcProcessGeneralReader>,
    pub memory_current: Mutex<CgroupFSV2MemoryCurrentReader>,
    pub memory_events: Mutex<CgroupFSV2MemoryEventReader>,
    pub memory_pressure: Mutex<ProcProcessGeneralReader>,
    pub memory_peak: Mutex<CgroupFSV2MemoryPeakReader>,
    pub memory_stat: Mutex<CgroupFSV2MemoryStatReader>,
    pub pids_current: Mutex<CgroupFSV2PidsCurrentReader>,
    pub pids_event: Mutex<CgroupFSV2PidsEventReader>,
    pub pids_peak: Mutex<CgroupFSV2PidsPeakReader>,
    pub cgroup_path: PathBuf,
}

impl CgroupReader {
    pub fn new(path: &str) -> Result<Self> {
        let base_path = Path::new(CGROUP_V2_MOUNT_PATH).join(path);

        let cpu_stat: Mutex<CgroupFSV2CPUStatReader> = Mutex::new(CgroupFSV2CPUStatReader::new(
            &base_path.join(CGROUP_CPU_STAT_FILE_SLUG),
        )?);
        let cgroup_events: Mutex<CgroupFSV2CgroupEventReader> = Mutex::new(
            CgroupFSV2CgroupEventReader::new(&base_path.join(CGROUP_EVENTS_FILE_SLUG))?,
        );
        let cgroup_procs: Mutex<CgroupFSV2CgroupProcsReader> = Mutex::new(
            CgroupFSV2CgroupProcsReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let memory_current: Mutex<CgroupFSV2MemoryCurrentReader> = Mutex::new(
            CgroupFSV2MemoryCurrentReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let memory_event: Mutex<CgroupFSV2MemoryEventReader> = Mutex::new(
            CgroupFSV2MemoryEventReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let memory_peak: Mutex<CgroupFSV2MemoryPeakReader> = Mutex::new(
            CgroupFSV2MemoryPeakReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let memory_stat: Mutex<CgroupFSV2MemoryStatReader> = Mutex::new(
            CgroupFSV2MemoryStatReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let pids_current: Mutex<CgroupFSV2PidsCurrentReader> = Mutex::new(
            CgroupFSV2PidsCurrentReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let pids_event: Mutex<CgroupFSV2PidsEventReader> = Mutex::new(
            CgroupFSV2PidsEventReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let pids_peak: Mutex<CgroupFSV2PidsPeakReader> = Mutex::new(CgroupFSV2PidsPeakReader::new(
            &base_path.join(CGROUP_CPU_STAT_FILE_SLUG),
        )?);
        let cpu_pressure: Mutex<ProcProcessGeneralReader> = Mutex::new(
            ProcProcessGeneralReader::new(&base_path.join(CGROUP_CPU_PRESSURE_FILE_SLUG))?,
        );
        let memory_pressure: Mutex<ProcProcessGeneralReader> = Mutex::new(
            ProcProcessGeneralReader::new(&base_path.join(CGROUP_CPU_STAT_FILE_SLUG))?,
        );
        let io_pressure: Mutex<ProcProcessGeneralReader> = Mutex::new(
            ProcProcessGeneralReader::new(&base_path.join(CGROUP_IO_PRESSURE_FILE_SLUG))?,
        );
        Ok(Self {
            cgroup_events: cgroup_events,
            cgroup_procs: cgroup_procs,
            cpu_pressure: cpu_pressure,
            cpu_stat: cpu_stat,
            io_pressure: io_pressure,
            memory_current: memory_current,
            memory_events: memory_event,
            memory_pressure: memory_pressure,
            memory_peak: memory_peak,
            memory_stat: memory_stat,
            pids_current: pids_current,
            pids_event: pids_event,
            pids_peak: pids_peak,
            cgroup_path: base_path,
        })
    }
}

#[derive(Debug, Default)]
pub struct Cgroups {
    pub cgroups: HashMap<&str, CgroupReader, KinsightHashBuild>,
}

impl Cgroups {
    pub fn new() -> Self {
        Self {
            cgroups: HashMap::with_hasher(KinsightHashBuild::default()),
        }
    }

    pub fn add(&self, path: &str) -> bool {
        // here if error occurs the pid have vanished from memory
        // before we catch it, so no need to worry just return false
        let pinned = self.cgroups.pin();
        match CgroupReader::new(path) {
            Ok(reader) => {
                pinned.insert(path, reader);
                return true;
            }
            Err(_) => false,
        }
    }

    pub fn remove(&self, path: &str) -> bool {
        let pinned = self.cgroups.pin();
        match pinned.remove(&path) {
            Some(_) => true,
            None => false,
        }
    }

    pub fn broadcast_metrics(
        &self,
        message_pool: &MessagePool<CgroupMetrics>,
        transmitter: &Sender<Arc<RwLock<CgroupMetrics>>>,
    ) {
    }

    pub fn gather_pid_metrics(
        &self,
        cgroup_reader: &CgroupReader,
        message: &mut CgroupMetrics,
    ) -> bool {
    }
}
