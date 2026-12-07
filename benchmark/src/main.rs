use std::collections::HashSet;
use std::env;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

// ============================================================
// Configuration
// ============================================================

const TOTAL_PROCESSES: usize = 100_000;
const DISPATCHER_THREADS: usize = 16;

const PROCESS_LIFETIME_MS: u64 = 10;
const DISPATCH_INTERVAL_US: u64 = 100;

const MAX_CHILDREN_PER_THREAD: usize = 32;

// ============================================================
// Worker statistics
// ============================================================

#[derive(Debug, Default)]
struct WorkerStats {
    spawned: usize,
    completed: usize,
    failed: usize,
    unsuccessful_exits: usize,
    child_ids: HashSet<u32>,
}

// ============================================================
// Process creation
// ============================================================

#[inline]
fn spawn_process(lifetime: &str) -> std::io::Result<Child> {
    Command::new("./simulate.exe")
        .arg("1")
        // Command::new("/bin/sleep")
        //     .arg(lifetime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

// ============================================================
// Reap terminated processes
// ============================================================

#[inline]
fn reap_children(children: &mut Vec<Child>, stats: &mut WorkerStats) {
    let mut index = 0;

    while index < children.len() {
        match children[index].try_wait() {
            Ok(Some(status)) => {
                let child = children.swap_remove(index);
                stats.child_ids.insert(child.id());
                stats.completed += 1;

                if !status.success() {
                    stats.unsuccessful_exits += 1;
                }
            }

            Ok(None) => {
                index += 1;
            }

            Err(_) => {
                // Retain the child so that it can be reaped later.
                index += 1;
            }
        }
    }
}

fn save_set_to_csv(set: &HashSet<u32>, path: &str) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);

    // Optional: write a CSV header
    writeln!(writer, "pid")?;

    // Write each item on its own row
    for item in set {
        writeln!(writer, "{}", item)?;
    }

    writer.flush()?;
    Ok(())
}

// ============================================================
// Dispatcher worker
// ============================================================

fn dispatcher(thread_id: usize, process_count: usize, barrier: Arc<Barrier>) -> WorkerStats {
    let mut stats = WorkerStats::default();

    let mut children: Vec<Child> = Vec::with_capacity(MAX_CHILDREN_PER_THREAD);

    // Convert milliseconds to seconds only once per thread.
    let lifetime = format!("{:.6}", PROCESS_LIFETIME_MS as f64 / 1000.0);

    let dispatch_interval = Duration::from_micros(DISPATCH_INTERVAL_US);

    let reap_interval = Duration::from_micros(100);

    // Start all dispatcher threads simultaneously.
    barrier.wait();

    let mut next_dispatch = Instant::now();

    for _ in 0..process_count {
        // Apply dispatch pacing.
        let now = Instant::now();

        if next_dispatch > now {
            thread::sleep(next_dispatch - now);
        }

        // Remove processes that have already terminated.
        reap_children(&mut children, &mut stats);

        // Bound the number of concurrent child processes.
        while children.len() >= MAX_CHILDREN_PER_THREAD {
            thread::sleep(reap_interval);
            reap_children(&mut children, &mut stats);
        }

        // Spawn a new OS process.
        match spawn_process(&lifetime) {
            Ok(child) => {
                children.push(child);
                stats.spawned += 1;
            }

            Err(_) => {
                stats.failed += 1;
            }
        }

        // Schedule the next dispatch without catch-up bursts.
        next_dispatch = Instant::now() + dispatch_interval;
    }

    // Wait for the remaining processes.
    for mut child in children.drain(..) {
        match child.wait() {
            Ok(status) => {
                stats.completed += 1;

                if !status.success() {
                    stats.unsuccessful_exits += 1;
                }
            }

            Err(_) => {
                stats.failed += 1;
            }
        }
    }

    println!(
        "Thread {:02}: spawned={}, completed={}, failed={}",
        thread_id, stats.spawned, stats.completed, stats.failed
    );

    save_set_to_csv(&stats.child_ids, "pids.csv").unwrap_or_default();
    stats
}

// ============================================================
// Main
// ============================================================

fn main() {
    let barrier = Arc::new(Barrier::new(DISPATCHER_THREADS + 1));

    let mut handles = Vec::with_capacity(DISPATCHER_THREADS);

    let processes_per_thread = TOTAL_PROCESSES / DISPATCHER_THREADS;

    let remainder = TOTAL_PROCESSES % DISPATCHER_THREADS;

    println!("==========================================");
    println!("     Short-lived Process Generator");
    println!("==========================================");
    println!("Total processes    : {}", TOTAL_PROCESSES);
    println!("Dispatcher threads : {}", DISPATCHER_THREADS);
    println!("Process lifetime   : {} ms", PROCESS_LIFETIME_MS);
    println!("Dispatch interval  : {} us", DISPATCH_INTERVAL_US);
    println!(
        "Maximum concurrency: {}",
        DISPATCHER_THREADS * MAX_CHILDREN_PER_THREAD
    );
    println!("==========================================");

    for thread_id in 0..DISPATCHER_THREADS {
        let barrier = Arc::clone(&barrier);

        let process_count = processes_per_thread + usize::from(thread_id < remainder);

        let handle = thread::spawn(move || dispatcher(thread_id, process_count, barrier));

        handles.push(handle);
    }

    let start = Instant::now();

    // Release all dispatcher threads.
    barrier.wait();

    let mut total = WorkerStats::default();

    for handle in handles {
        let stats = handle.join().expect("Dispatcher panicked");

        total.spawned += stats.spawned;
        total.completed += stats.completed;
        total.failed += stats.failed;
        total.unsuccessful_exits += stats.unsuccessful_exits;
    }

    let elapsed = start.elapsed().as_secs_f64();

    println!("\n==========================================");
    println!("             Experiment Results");
    println!("==========================================");
    println!("Requested processes : {}", TOTAL_PROCESSES);
    println!("Spawned processes   : {}", total.spawned);
    println!("Completed processes : {}", total.completed);
    println!("Failed operations   : {}", total.failed);
    println!("Unsuccessful exits  : {}", total.unsuccessful_exits);
    println!("Total execution time: {:.4} seconds", elapsed);
    println!(
        "Spawn throughput    : {:.2} processes/sec",
        total.spawned as f64 / elapsed
    );
    println!(
        "Completion rate     : {:.2} processes/sec",
        total.completed as f64 / elapsed
    );
    println!("==========================================");
}
