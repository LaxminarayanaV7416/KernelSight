use kinsight_common::Config;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::utils::signal_handler;
use kinsight_ebpf::TaskStatsListener;
use kinsight_ebpf::netlink_events_loop;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn main() -> Result<()> {
    let signaller: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    signal_handler(&signaller);
    let listen = TaskStatsListener::new(Arc::clone(&signaller))?;
    let thread = listen.listen(Arc::clone(&signaller))?;
    //     let thread = netlink_events_loop(Arc::clone(&signaller))?;
    //
    thread.join().map_err(|_| {
        ProcParserError::ThreadSpawningError("NetLinkEventsThread panicked".to_string())
    })?;
    Ok(())
}
