use kinsight_common::Config;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::update_ulimit;
use kinsight_common::utils::signal_handler;
use kinsight_ebpf::TaskStatsListener;
use kinsight_ebpf::netlink_events_loop;
use kinsight_parser::kinsight_initializer;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;

const PATH: &str = "/home/lax/Documents/perf_insight_lite/config.toml";
static CONFIG: LazyLock<Box<Config>> = LazyLock::new(|| {
    let content = std::fs::read_to_string(PATH)
        .map_err(|err| ProcParserError::FileReadError(err.to_string()))
        .unwrap_or_else(|e| panic!("Config error: {e:?}"));

    let parsed: Config = basic_toml::from_str(&content)
        .map_err(|err| ProcParserError::FileDoesntExistError(err.to_string())) // or your variant
        .unwrap_or_else(|e| panic!("Config error: {e:?}"));

    Box::new(parsed)
});

fn main() -> Result<()> {
    update_ulimit();

    let signaller: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    signal_handler(&signaller);
    // let listen = TaskStatsListener::new(Arc::clone(&signaller))?;
    // let thread = listen.listen(Arc::clone(&signaller))?;
    // let thread = netlink_events_loop(Arc::clone(&signaller))?;
    // //
    // thread.join().map_err(|_| {
    //     ProcParserError::ThreadSpawningError("NetLinkEventsThread panicked".to_string())
    // })?;
    let threads = kinsight_initializer(Arc::clone(&signaller), &CONFIG)?;
    for thread in threads {
        thread.join().unwrap();
    }
    Ok(())
}
