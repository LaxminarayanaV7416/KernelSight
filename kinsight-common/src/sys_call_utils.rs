use super::errors::{ProcParserError, Result};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::sched_getaffinity;
use rustix::time::{ClockId, clock_gettime};

pub fn get_available_core_count() -> Result<usize> {
    let cpu_set = sched_getaffinity(None).map_err(|err| {
        ProcParserError::SysCallError(format!("Sched Affinity Sys call Error: {err}"))
    })?;

    Ok(cpu_set.count() as usize)
}

pub fn monotonic() -> f64 {
    // this is the rustix version and I feel its way faster than libc wrapper
    // this returns the seconds + nano seconds after precision
    let real_time = clock_gettime(ClockId::MonotonicCoarse);
    (real_time.tv_sec as f64) + (real_time.tv_nsec as f64 / 1_000_000_000.0)
}

pub fn update_ulimit() -> bool {
    let mut limit: Rlimit = getrlimit(Resource::Nofile);
    limit.current = limit.maximum;
    match setrlimit(Resource::Nofile, limit) {
        Ok(_) => true,
        Err(_) => false,
    }
}
