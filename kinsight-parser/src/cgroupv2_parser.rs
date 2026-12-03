use super::kinsight_utils::KinsightHashBuild;
use kinsight_cgroups_v2::CgroupFSV2CPUStatReader;
use kinsight_cgroups_v2::CgroupFSV2CgroupEventReader;
use kinsight_cgroups_v2::CgroupFSV2CgroupProcsReader;
use kinsight_cgroups_v2::CgroupFSV2MemoryCurrentReader;
use kinsight_cgroups_v2::CgroupFSV2MemoryEventReader;
use kinsight_cgroups_v2::CgroupFSV2MemoryPeakReader;
use kinsight_cgroups_v2::CgroupFSV2MemoryStatReader;
use kinsight_cgroups_v2::CgroupFSV2PidsCurrentReader;
use kinsight_cgroups_v2::CgroupFSV2PidsEventReader;
use kinsight_cgroups_v2::CgroupFSV2PidsPeakReader;
use kinsight_common::KinsightDataParserTrait;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::cgroup_constants::{
    CGROUP_CPU_PRESSURE_FILE_SLUG, CGROUP_CPU_STAT_FILE_SLUG, CGROUP_EVENTS_FILE_SLUG,
    CGROUP_IO_PRESSURE_FILE_SLUG, CGROUP_MEMORY_CURRENT_FILE_SLUG, CGROUP_MEMORY_EVENTS_FILE_SLUG,
    CGROUP_MEMORY_PEAK_FILE_SLUG, CGROUP_MEMORY_PRESSURE_FILE_SLUG, CGROUP_MEMORY_STAT_FILE_SLUG,
    CGROUP_PIDS_CURRENT_FILE_SLUG, CGROUP_PIDS_EVENTS_FILE_SLUG, CGROUP_PIDS_PEAK_FILE_SLUG,
    CGROUP_PROCS_FILE_SLUG, CGROUP_V2_MOUNT_PATH,
};
use kinsight_common::monotonic;
use kinsight_proc_parser::ProcProcessGeneralReader;
use kinsight_writer::CgroupMetrics;
use kinsight_writer::MessagePool;
use papaya::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::mpsc::Sender;

fn read_trimmed(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map(|value| value.trim().to_owned())
        .map_err(|error| {
            ProcParserError::FileReadError(format!("failed to read {}: {error}", path.display(),))
        })
}

fn read_u64(path: &Path) -> Result<u64> {
    read_trimmed(path)?.parse::<u64>().map_err(|error| {
        ProcParserError::FileReadError(format!("failed to parse {}: {error}", path.display(),))
    })
}

fn read_limit(path: &Path) -> Result<Option<u64>> {
    let value = read_trimmed(path)?;

    if value == "max" {
        return Ok(None);
    }

    value.parse::<u64>().map(Some).map_err(|error| {
        ProcParserError::FileReadError(format!("failed to parse {}: {error}", path.display(),))
    })
}

fn read_bool(path: &Path) -> Result<bool> {
    Ok(read_u64(path)? != 0)
}

fn read_cpu_max(path: &Path) -> Result<(Option<u64>, u64)> {
    let value = read_trimmed(path)?;
    let mut fields = value.split_ascii_whitespace();

    let quota = match fields.next() {
        Some("max") => None,
        Some(value) => Some(value.parse::<u64>().map_err(|error| {
            ProcParserError::FileReadError(format!(
                "failed to parse {} quota: {error}",
                path.display(),
            ))
        })?),
        None => {
            return Err(ProcParserError::FileReadError(format!(
                "{} is empty",
                path.display(),
            )));
        }
    };

    let period = fields
        .next()
        .ok_or_else(|| {
            ProcParserError::FileReadError(format!("{} has no period", path.display(),))
        })?
        .parse::<u64>()
        .map_err(|error| {
            ProcParserError::FileReadError(format!(
                "failed to parse {} period: {error}",
                path.display(),
            ))
        })?;

    Ok((quota, period))
}

#[derive(Debug, Default)]
pub struct CgroupStaticProperties {
    pub full_path: String,
    pub name: String,
    pub inode_number: u64,

    pub tids_max: Option<u64>,
    pub memory_min: Option<u64>,
    pub memory_low: Option<u64>,
    pub memory_high: Option<u64>,
    pub memory_max: Option<u64>,
    pub memory_swap_max: Option<u64>,
    pub memory_zswap_max: Option<u64>,
    pub memory_oom_group: bool,
    pub memory_zswap_writeback: bool,

    pub cpu_weight: u64,
    pub cpu_max_usec: Option<u64>,
    pub cpu_max_period_usec: u64,

    pub cpuset_cpus: String,
    pub cpuset_cpus_effective: String,
    pub cpuset_mems: String,
    pub cpuset_mems_effective: String,
}

pub struct CgroupReader {
    // Continuously sampled readers.
    pub cgroup_events: Mutex<CgroupFSV2CgroupEventReader>,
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
    pub cgroup_procs: Mutex<CgroupFSV2CgroupProcsReader>,

    // Add when implemented:
    // pub io_stat: Mutex<CgroupFSV2IoStatReader>,
    // pub memory_events_local: Mutex<CgroupFSV2MemoryEventReader>,
    // pub memory_swap_current: Mutex<CgroupFSV2MemorySwapCurrentReader>,
    // pub memory_swap_events: Mutex<CgroupFSV2MemorySwapEventReader>,
    // pub memory_numa_stat: Mutex<CgroupFSV2MemoryNumaStatReader>,
    // pub cgroup_stat: Mutex<CgroupFSV2CgroupStatReader>,
    pub properties: CgroupStaticProperties,
    pub previous_timestamp: Mutex<f64>,
    pub cgroup_path: String,
}

impl CgroupReader {
    pub fn new(path: &str) -> Result<Self> {
        let base_path = Path::new(CGROUP_V2_MOUNT_PATH).join(path);

        let cpu_stat = Mutex::new(CgroupFSV2CPUStatReader::new(
            &base_path.join(CGROUP_CPU_STAT_FILE_SLUG),
        )?);
        let cgroup_events = Mutex::new(CgroupFSV2CgroupEventReader::new(
            &base_path.join(CGROUP_EVENTS_FILE_SLUG),
        )?);
        let cgroup_procs = Mutex::new(CgroupFSV2CgroupProcsReader::new(
            &base_path.join(CGROUP_PROCS_FILE_SLUG),
        )?);
        let memory_current = Mutex::new(CgroupFSV2MemoryCurrentReader::new(
            &base_path.join(CGROUP_MEMORY_CURRENT_FILE_SLUG),
        )?);
        let memory_events = Mutex::new(CgroupFSV2MemoryEventReader::new(
            &base_path.join(CGROUP_MEMORY_EVENTS_FILE_SLUG),
        )?);
        let memory_peak = Mutex::new(CgroupFSV2MemoryPeakReader::new(
            &base_path.join(CGROUP_MEMORY_PEAK_FILE_SLUG),
        )?);
        let memory_stat = Mutex::new(CgroupFSV2MemoryStatReader::new(
            &base_path.join(CGROUP_MEMORY_STAT_FILE_SLUG),
        )?);
        let pids_current = Mutex::new(CgroupFSV2PidsCurrentReader::new(
            &base_path.join(CGROUP_PIDS_CURRENT_FILE_SLUG),
        )?);
        let pids_event = Mutex::new(CgroupFSV2PidsEventReader::new(
            &base_path.join(CGROUP_PIDS_EVENTS_FILE_SLUG),
        )?);
        let pids_peak = Mutex::new(CgroupFSV2PidsPeakReader::new(
            &base_path.join(CGROUP_PIDS_PEAK_FILE_SLUG),
        )?);
        let cpu_pressure = Mutex::new(ProcProcessGeneralReader::new(
            &base_path.join(CGROUP_CPU_PRESSURE_FILE_SLUG),
        )?);
        let memory_pressure = Mutex::new(ProcProcessGeneralReader::new(
            &base_path.join(CGROUP_MEMORY_PRESSURE_FILE_SLUG),
        )?);
        let io_pressure = Mutex::new(ProcProcessGeneralReader::new(
            &base_path.join(CGROUP_IO_PRESSURE_FILE_SLUG),
        )?);
        let properties = CgroupStaticProperties::default();

        Ok(Self {
            cgroup_events: cgroup_events,
            cgroup_procs: cgroup_procs,
            cpu_pressure: cpu_pressure,
            cpu_stat: cpu_stat,
            io_pressure: io_pressure,
            memory_current: memory_current,
            memory_events: memory_events,
            memory_pressure: memory_pressure,
            memory_peak: memory_peak,
            memory_stat: memory_stat,
            pids_current: pids_current,
            pids_event: pids_event,
            pids_peak: pids_peak,
            properties: properties,
            cgroup_path: path.to_owned(),
            previous_timestamp: Mutex::new(0.0),
        })
    }
}

pub struct Cgroups {
    pub cgroups: HashMap<String, CgroupReader, KinsightHashBuild>,
}

impl Cgroups {
    pub fn new() -> Self {
        Self {
            cgroups: HashMap::with_hasher(KinsightHashBuild::default()),
        }
    }

    pub fn add(&self, path: &str) -> bool {
        let pinned = self.cgroups.pin();
        if pinned.contains_key(path) {
            return true;
        }
        let reader = match CgroupReader::new(path) {
            Ok(reader) => reader,
            Err(error) => {
                eprintln!("[CGROUP] Failed to initialize {path}: {error}");
                return false;
            }
        };
        pinned.insert(path.to_owned(), reader);
        true
    }

    pub fn remove(&self, path: &str) -> bool {
        self.cgroups.pin().remove(path).is_some()
    }

    pub fn broadcast_metrics(
        &self,
        message_pool: &MessagePool<CgroupMetrics>,
        transmitter: &Sender<Arc<RwLock<CgroupMetrics>>>,
    ) {
        let mut cgroups_to_remove = Vec::new();

        {
            let pinned = self.cgroups.pin();

            for (path, cgroup_reader) in pinned.iter() {
                let Some(slot) = message_pool.acquire() else {
                    continue;
                };

                let populated = match slot.write() {
                    Ok(mut message) => self.gather_cgroup_metrics(cgroup_reader, &mut message),
                    Err(_) => false,
                };

                if !populated {
                    cgroups_to_remove.push(path.clone());
                    continue;
                }

                if transmitter.send(slot).is_err() {
                    // The consumer has stopped. Continuing to gather only wastes
                    // resources, so end this broadcast pass.
                    break;
                }
            }
        }

        for path in cgroups_to_remove {
            self.remove(&path);
        }
    }

    pub fn gather_cgroup_metrics(
        &self,
        cgroup_reader: &CgroupReader,
        message: &mut CgroupMetrics,
    ) -> bool {
        let (cpu_current, cpu_previous) = {
            let Ok(mut reader) = cgroup_reader.cpu_stat.lock() else {
                return false;
            };

            if !reader.read_and_parse() {
                return false;
            }
            (*reader.values(), *reader.prev_values())
        };

        let (cpu_pressure_current, cpu_pressure_previous) = {
            let Ok(mut reader) = cgroup_reader.cpu_pressure.lock() else {
                return false;
            };
            if !reader.read_and_parse() {
                return false;
            }
            (*reader.values(), *reader.prev_values())
        };

        let (io_pressure_current, io_pressure_previous) = {
            let Ok(mut reader) = cgroup_reader.io_pressure.lock() else {
                return false;
            };
            if !reader.read_and_parse() {
                return false;
            }
            (*reader.values(), *reader.prev_values())
        };

        let (memory_pressure_current, memory_pressure_previous) = {
            let Ok(mut reader) = cgroup_reader.memory_pressure.lock() else {
                return false;
            };
            if !reader.read_and_parse() {
                return false;
            }
            (*reader.values(), *reader.prev_values())
        };

        let tids_current = {
            let Ok(mut reader) = cgroup_reader.pids_current.lock() else {
                return false;
            };
            if !reader.read_and_parse() {
                return false;
            }
            reader.values().pids
        };

        let current_time = monotonic();

        let previous_time = {
            let Ok(mut previous_timestamp) = cgroup_reader.previous_timestamp.lock() else {
                return false;
            };
            let previous_time = *previous_timestamp;
            *previous_timestamp = current_time;
            previous_time
        };

        let elapsed_seconds = (current_time - previous_time).max(0.0);
        let elapsed_microseconds = elapsed_seconds * 1_000_000.0;

        message.time = current_time;
        message.time_delta = elapsed_seconds;

        message.full_path.clear();
        message
            .full_path
            .push_str(&cgroup_reader.properties.full_path);

        message.tids_max = cgroup_reader.properties.tids_max;
        message.memory_min = cgroup_reader.properties.memory_min;
        message.memory_low = cgroup_reader.properties.memory_low;
        message.memory_high = cgroup_reader.properties.memory_high;
        message.memory_max = cgroup_reader.properties.memory_max;
        message.memory_swap_max = cgroup_reader.properties.memory_swap_max;
        message.memory_zswap_max = cgroup_reader.properties.memory_zswap_max;
        message.memory_oom_group = cgroup_reader.properties.memory_oom_group;
        message.memory_zswap_writeback = cgroup_reader.properties.memory_zswap_writeback;
        message.cpu_weight = cgroup_reader.properties.cpu_weight;
        message.cpu_max_usec = cgroup_reader.properties.cpu_max_usec;
        message.cpu_max_period_usec = cgroup_reader.properties.cpu_max_period_usec;

        message.cpuset_cpus.clear();
        message
            .cpuset_cpus
            .push_str(&cgroup_reader.properties.cpuset_cpus);

        message.cpuset_cpus_effective.clear();
        message
            .cpuset_cpus_effective
            .push_str(&cgroup_reader.properties.cpuset_cpus_effective);

        message.cpuset_mems.clear();
        message
            .cpuset_mems
            .push_str(&cgroup_reader.properties.cpuset_mems);

        message.cpuset_mems_effective.clear();
        message
            .cpuset_mems_effective
            .push_str(&cgroup_reader.properties.cpuset_mems_effective);

        if elapsed_microseconds > 0.0 {
            message.usage_pct = 100.0
                * cpu_current
                    .usage_usec
                    .saturating_sub(cpu_previous.usage_usec) as f64
                / elapsed_microseconds;

            message.user_pct = 100.0
                * cpu_current.user_usec.saturating_sub(cpu_previous.user_usec) as f64
                / elapsed_microseconds;

            message.system_pct = 100.0
                * cpu_current
                    .system_usec
                    .saturating_sub(cpu_previous.system_usec) as f64
                / elapsed_microseconds;

            message.nr_periods_per_sec = cpu_current
                .nr_periods
                .saturating_sub(cpu_previous.nr_periods)
                as f64
                / elapsed_seconds;

            message.nr_throttled_per_sec = cpu_current
                .nr_throttled
                .saturating_sub(cpu_previous.nr_throttled)
                as f64
                / elapsed_seconds;

            message.throttled_pct = 100.0
                * cpu_current
                    .throttled_usec
                    .saturating_sub(cpu_previous.throttled_usec) as f64
                / elapsed_microseconds;

            message.cpu_some_pct = 100.0
                * cpu_pressure_current
                    .some_total
                    .saturating_sub(cpu_pressure_previous.some_total) as f64
                / elapsed_microseconds;

            message.cpu_full_pct = 100.0
                * cpu_pressure_current
                    .full_total
                    .saturating_sub(cpu_pressure_previous.full_total) as f64
                / elapsed_microseconds;

            message.io_some_pct = 100.0
                * io_pressure_current
                    .some_total
                    .saturating_sub(io_pressure_previous.some_total) as f64
                / elapsed_microseconds;

            message.io_full_pct = 100.0
                * io_pressure_current
                    .full_total
                    .saturating_sub(io_pressure_previous.full_total) as f64
                / elapsed_microseconds;

            message.memory_some_pct = 100.0
                * memory_pressure_current
                    .some_total
                    .saturating_sub(memory_pressure_previous.some_total) as f64
                / elapsed_microseconds;

            message.memory_full_pct = 100.0
                * memory_pressure_current
                    .full_total
                    .saturating_sub(memory_pressure_previous.full_total) as f64
                / elapsed_microseconds;
        } else {
            message.usage_pct = 0.0;
            message.user_pct = 0.0;
            message.system_pct = 0.0;
            message.nr_periods_per_sec = 0.0;
            message.nr_throttled_per_sec = 0.0;
            message.throttled_pct = 0.0;
            message.cpu_some_pct = 0.0;
            message.cpu_full_pct = 0.0;
            message.io_some_pct = 0.0;
            message.io_full_pct = 0.0;
            message.memory_some_pct = 0.0;
            message.memory_full_pct = 0.0;
        }

        message.tids_current = tids_current;

        true
    }
}
