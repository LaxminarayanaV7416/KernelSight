use super::utils::{align4, read_u16, read_u32, read_u64};
use kinsight_common::CPU_CORES;
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_common::monotonic;
use kinsight_writer::CpuPIDMetrics;
use kinsight_writer::MessagePool;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::net::{
    self, AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType,
    netlink::{self, SocketAddrNetlink},
};
use rustix::time::Timespec;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;

// Netlink protocol
const NLMSG_ERROR: u16 = 2;
const NLMSG_OVERRUN: u16 = 4;

const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;

// Generic Netlink controller
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;

const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

// Taskstats commands
const TASKSTATS_CMD_GET: u8 = 1;
const TASKSTATS_CMD_NEW: u8 = 2;

const TASKSTATS_CMD_ATTR_REGISTER_CPUMASK: u16 = 3;
const TASKSTATS_CMD_ATTR_DEREGISTER_CPUMASK: u16 = 4;

// Taskstats response attributes
const TASKSTATS_TYPE_PID: u16 = 1;
const TASKSTATS_TYPE_TGID: u16 = 2;
const TASKSTATS_TYPE_STATS: u16 = 3;
const TASKSTATS_TYPE_AGGR_PID: u16 = 4;
const TASKSTATS_TYPE_AGGR_TGID: u16 = 5;

// Netlink header sizes
const NLMSG_HDR_LEN: usize = 16;
const GENL_HDR_LEN: usize = 4;
const NLA_HDR_LEN: usize = 4;

const NLA_TYPE_MASK: u16 = 0x3fff;

// Since Taskstats version 12:
// This flag identifies the last task exiting a thread group.
const AGROUP: u8 = 0x20;

#[derive(Debug)]
struct NetlinkMessage<'a> {
    kind: u16,
    sequence: u32,
    payload: &'a [u8],
}

struct Attributes<'a> {
    buffer: &'a [u8],
}

impl<'a> Attributes<'a> {
    fn new(buffer: &'a [u8]) -> Self {
        Self { buffer }
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.buffer.len() < NLA_HDR_LEN {
            return None;
        }
        let len = read_u16(self.buffer, 0) as usize;
        let kind = read_u16(self.buffer, 2) & NLA_TYPE_MASK;

        if len < NLA_HDR_LEN || len > self.buffer.len() {
            self.buffer = &[];
            return None;
        }

        let payload = &self.buffer[NLA_HDR_LEN..len];
        let next = align4(len).min(self.buffer.len());
        self.buffer = &self.buffer[next..];
        Some((kind, payload))
    }
}

struct Messages<'a> {
    buffer: &'a [u8],
}

impl<'a> Messages<'a> {
    fn new(buffer: &'a [u8]) -> Self {
        Self { buffer }
    }
}

impl<'a> Iterator for Messages<'a> {
    type Item = NetlinkMessage<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.buffer.len() < NLMSG_HDR_LEN {
            return None;
        }
        let len = read_u32(self.buffer, 0) as usize;
        if len < NLMSG_HDR_LEN || len > self.buffer.len() {
            self.buffer = &[];
            return None;
        }
        let kind = read_u16(self.buffer, 4);
        let sequence = read_u32(self.buffer, 8);
        let payload = &self.buffer[NLMSG_HDR_LEN..len];
        let next = align4(len).min(self.buffer.len());
        self.buffer = &self.buffer[next..];
        Some(NetlinkMessage {
            kind,
            sequence,
            payload,
        })
    }
}

// #[derive(Debug)]
// pub struct TaskStats<'a> {
//     pub version: u16,
//     pub time: f64,
//     pub comm: &'a str,
// }
//
// impl<'a> TaskStats<'a> {
//     pub fn parse(
//         data: &'a [u8],
//         slot: Option<Arc<RwLock<CpuPIDMetrics>>>,
//     ) -> Option<Arc<RwLock<CpuPIDMetrics>>> {
//         // Fields through involuntary_context_switches require bytes through 288.
//         if data.len() < 288 {
//             return None;
//         }
//         let version = read_u16(data, 0);
//         if version >= 10 && data.len() < 352 {
//             return None;
//         }
//         if version >= 12 && data.len() < 372 {
//             return None;
//         }
//         let comm_bytes = data.get(80..112)?;
//         let comm_len = comm_bytes
//             .iter()
//             .position(|&x| x == 0)
//             .unwrap_or(comm_bytes.len());
//
//         let comm = std::str::from_utf8(&comm_bytes[..comm_len]).unwrap_or("<non-UTF8>");
//
//         match slot {
//             Some(pool_slot) => match pool_slot.write() {
//                 Ok(mut message) => {
//                     message.pid = read_u32(data, 128) as u64;
//                     message.time = monotonic();
//                     message.time_delta = 0.0;
//                     message.ppid = read_u32(data, 132) as u64;
//                     message.process_state = 'X';
//                     message.user_cpu_time = read_u64(data, 152);
//                     message.system_cpu_time = read_u64(data, 160);
//                     message.total_cpu_time = message.user_cpu_time + message.system_cpu_time;
//                     message.num_threads = 0;
//                     message.voluntary_ctxt = read_u64(data, 272);
//                     message.non_voluntary_ctxt = read_u64(data, 280);
//                     message.ctxt_switch_time_delta = 0;
//                     message.minor_page_fault = read_u64(data, 168);
//                     message.major_page_fault = read_u64(data, 176);
//                     message.scheduling_runtime = 0;
//                     message.runqueue_wait_time = read_u64(data, 24);
//                     message.timeslices = 0;
//                     message.last_cpu_used = 0;
//                     message.scheduling_policy = 0;
//                     message.cpu_affinity = 0;
//                     message.process_start_time = if version >= 10 {
//                         read_u64(data, 344)
//                     } else {
//                         read_u32(data, 136) as u64
//                     };
//                     message.total_program_size = 0;
//                     message.resident_set_size = read_u64(data, 200);
//                     message.shared_data = 0;
//                     message.cgroup = "".to_string();
//                     message.comm = comm.to_string();
//                     message.cmdline = "".to_string();
//                 }
//             },
//             None => (),
//         }
//     }
// }

fn fill_taskstats_metrics(pid: u32, data: &[u8], message: &mut CpuPIDMetrics) -> bool {
    if data.len() < 288 {
        return false;
    }
    let comm = &data[80..112];
    let end = comm
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(comm.len());
    let comm = std::str::from_utf8(&comm[..end]).unwrap_or("<non-UTF8>");

    // CpuPIDMetrics uses /proc clock ticks; TASKSTATS reports microseconds.
    let to_ticks = |micros: u64| {
        ((u128::from(micros) * u128::from(*kinsight_common::CPU_HZ)) / 1_000_000)
            .min(u128::from(u64::MAX)) as u64
    };
    let user_cpu_time = to_ticks(read_u64(data, 152));
    let system_cpu_time = to_ticks(read_u64(data, 160));

    // Reuse the command string allocation and reset fields not supplied by TASKSTATS.
    let mut name = std::mem::take(&mut message.comm);
    name.clear();
    name.push_str(comm);

    *message = CpuPIDMetrics {
        time: monotonic(),
        pid: u64::from(pid),
        ppid: u64::from(read_u32(data, 132)),
        process_state: 'X',
        user_cpu_time,
        system_cpu_time,
        total_cpu_time: user_cpu_time.saturating_add(system_cpu_time),
        minor_page_fault: read_u64(data, 168),
        major_page_fault: read_u64(data, 176),
        voluntary_ctxt: read_u64(data, 272),
        non_voluntary_ctxt: read_u64(data, 280),
        runqueue_wait_time: read_u64(data, 24),
        comm: name,
        cgroup: "TASKSTAT".to_string(),
        ..CpuPIDMetrics::default()
    };
    true
}

fn create_socket() -> Result<OwnedFd> {
    let socket = net::socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC,
        Some(netlink::GENERIC),
    )
    .map_err(|_| {
        ProcParserError::NetLinkError("NetLink TaskStat Socket subscription Error".to_string())
    })?;
    let local_addr = SocketAddrNetlink::new(0, 0);
    net::bind(&socket, &local_addr).map_err(|_| {
        ProcParserError::NetLinkError("NetLink TaskStat Socket binding Error".to_string())
    })?;
    net::sockopt::set_socket_recv_buffer_size(&socket, 4 * 1024 * 1024).map_err(|_| {
        ProcParserError::NetLinkError("NetLink TaskStat Socket buffer setting Error".to_string())
    })?;
    net::sockopt::set_socket_timeout(
        &socket,
        net::sockopt::Timeout::Recv,
        Some(std::time::Duration::from_secs(1)),
    )
    .map_err(|error| {
        ProcParserError::NetLinkError(format!("failed to set TASKSTATS receive timeout: {error}"))
    })?;
    Ok(socket)
}

fn send_request(
    socket: &OwnedFd,
    family_id: u16,
    command: u8,
    version: u8,
    flags: u16,
    sequence: u32,
    attribute_type: u16,
    attribute_payload: &[u8],
) -> Result<()> {
    let attribute_len = NLA_HDR_LEN + attribute_payload.len();
    let message_len = NLMSG_HDR_LEN + GENL_HDR_LEN + align4(attribute_len);
    let mut buffer = [0u8; 4096];
    if message_len > buffer.len() {
        return Err(ProcParserError::NetLinkError(format!(
            "Netlink Socket subscrption Message sending error"
        )));
    }
    // struct nlmsghdr
    buffer[0..4].copy_from_slice(&(message_len as u32).to_ne_bytes());
    buffer[4..6].copy_from_slice(&family_id.to_ne_bytes());
    buffer[6..8].copy_from_slice(&flags.to_ne_bytes());
    buffer[8..12].copy_from_slice(&sequence.to_ne_bytes());
    // struct genlmsghdr
    buffer[16] = command;
    buffer[17] = version;
    // struct nlattr
    buffer[20..22].copy_from_slice(&(attribute_len as u16).to_ne_bytes());
    buffer[22..24].copy_from_slice(&attribute_type.to_ne_bytes());
    // Attribute payload
    buffer[24..24 + attribute_payload.len()].copy_from_slice(attribute_payload);
    let kernel = SocketAddrNetlink::new(0, 0);
    net::sendto(socket, &buffer[..message_len], SendFlags::empty(), &kernel).map_err(|_| {
        ProcParserError::NetLinkError(
            "Netlink Socket subscrption Message sending error".to_string(),
        )
    })?;
    Ok(())
}

fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> rustix::io::Result<usize> {
    loop {
        match net::recvfrom(socket, &mut *buffer, RecvFlags::TRUNC) {
            Ok((copied, received, sender)) => {
                if received > copied {
                    return Err(Errno::MSGSIZE);
                }

                let Some(sender) = sender else {
                    continue;
                };

                let Ok(sender) = SocketAddrNetlink::try_from(sender) else {
                    continue;
                };

                // Kernel-originated Netlink messages use port ID zero.
                if sender.pid() != 0 {
                    continue;
                }

                return Ok(copied);
            }

            // Let the caller recheck its shutdown flag.
            Err(Errno::INTR) => return Err(Errno::INTR),

            Err(error) => return Err(error),
        }
    }
}

fn check_netlink_error(payload: &[u8]) -> Result<()> {
    if payload.len() < 4 {
        return Err(ProcParserError::NetLinkError(
            "truncated Netlink error payload".to_string(),
        ));
    }
    let error = read_u32(payload, 0) as i32;
    if error == 0 {
        return Ok(());
    }
    if error < 0 {
        let errno = Errno::from_raw_os_error(error.saturating_neg());
        return Err(ProcParserError::NetLinkError(format!(
            "Netlink request failed: {errno}"
        )));
    }
    Err(ProcParserError::NetLinkError(format!(
        "invalid positive Netlink error value: {error}"
    )))
}

fn resolve_taskstats_family(socket: &OwnedFd, signaller: Arc<AtomicBool>) -> Result<u16> {
    const SEQUENCE: u32 = 1;
    send_request(
        socket,
        GENL_ID_CTRL,
        CTRL_CMD_GETFAMILY,
        2,
        NLM_F_REQUEST,
        SEQUENCE,
        CTRL_ATTR_FAMILY_NAME,
        b"TASKSTATS\0",
    )?;

    let mut buffer = [0u8; 65536];
    loop {
        let len = match receive(socket, &mut buffer) {
            Ok(len) => len,
            Err(Errno::INTR) => {
                if signaller.load(Ordering::Relaxed) {
                    return Err(ProcParserError::NetLinkError(
                        "TASKSTATS family resolution interrupted by shutdown".to_string(),
                    ));
                }
                continue;
            }

            Err(error) => {
                return Err(ProcParserError::NetLinkError(format!(
                    "failed to receive TASKSTATS family response: {error}"
                )));
            }
        };

        for message in Messages::new(&buffer[..len]) {
            if message.sequence != SEQUENCE {
                continue;
            }
            if message.kind == NLMSG_ERROR {
                check_netlink_error(message.payload)?;
                continue;
            }
            if message.kind != GENL_ID_CTRL {
                continue;
            }
            let Some(attributes) = message.payload.get(GENL_HDR_LEN..) else {
                continue;
            };
            for (kind, payload) in Attributes::new(attributes) {
                if kind == CTRL_ATTR_FAMILY_ID {
                    return Ok(read_u16(payload, 0));
                }
            }
        }
    }
}

fn register_exit_events(socket: &OwnedFd, family_id: u16, cpu_list: &[u8]) -> Result<()> {
    const SEQUENCE: u32 = 2;
    send_request(
        socket,
        family_id,
        TASKSTATS_CMD_GET,
        1,
        NLM_F_REQUEST | NLM_F_ACK,
        SEQUENCE,
        TASKSTATS_CMD_ATTR_REGISTER_CPUMASK,
        cpu_list,
    )
}

// Returns false only when the output receiver has closed.
fn process_taskstats_message(
    payload: &[u8],
    message_pool: &MessagePool<CpuPIDMetrics>,
    transmitter: &Sender<Arc<RwLock<CpuPIDMetrics>>>,
) -> bool {
    if payload.len() < GENL_HDR_LEN || payload[0] != TASKSTATS_CMD_NEW {
        return true;
    }

    for (kind, nested) in Attributes::new(&payload[GENL_HDR_LEN..]) {
        // Publish per-task exits only. CpuPIDMetrics cannot distinguish
        // a TGID aggregate from a per-task record with the same ID.
        if kind != TASKSTATS_TYPE_AGGR_PID {
            continue;
        }

        let mut pid = None;
        let mut stats = None;
        for (kind, data) in Attributes::new(nested) {
            match kind {
                TASKSTATS_TYPE_PID if data.len() >= 4 => pid = Some(read_u32(data, 0)),
                TASKSTATS_TYPE_STATS => stats = Some(data),
                _ => {}
            }
        }

        let (Some(pid), Some(stats)) = (pid, stats) else {
            continue;
        };
        let Some(slot) = message_pool.acquire() else {
            continue; // Drop the event rather than grow the queue.
        };

        let populated = match slot.write() {
            Ok(mut message) => fill_taskstats_metrics(pid, stats, &mut message),
            Err(_) => false,
        };

        if populated && transmitter.send(slot).is_err() {
            return false;
        }
    }
    true
}

fn wait_for_registration_ack(
    socket: &OwnedFd,
    family_id: u16,
    message_pool: &MessagePool<CpuPIDMetrics>,
    transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
) -> Result<()> {
    const REGISTRATION_SEQUENCE: u32 = 2;

    let mut buffer = [0u8; 65536];

    loop {
        let len = receive(socket, &mut buffer).map_err(|error| {
            ProcParserError::NetLinkError(format!(
                "failed to receive TASKSTATS registration response: \
                 {error}"
            ))
        })?;

        for message in Messages::new(&buffer[..len]) {
            if message.sequence != REGISTRATION_SEQUENCE {
                // A TASKSTATS event can theoretically arrive alongside the
                // acknowledgement. Process it rather than dropping it.
                if message.kind == family_id {
                    process_taskstats_message(message.payload, &message_pool, &transmitter);
                }

                continue;
            }

            if message.kind != NLMSG_ERROR {
                continue;
            }

            check_netlink_error(message.payload)?;

            println!("[TASKSTATS] Registration acknowledged");
            return Ok(());
        }
    }
}

pub struct TaskStatsListener {
    socket: OwnedFd,
    family_id: u16,
    cpu_list: Vec<u8>,
}

impl TaskStatsListener {
    pub fn new(
        signaller: Arc<AtomicBool>,
        message_pool: &MessagePool<CpuPIDMetrics>,
        transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
    ) -> Result<Self> {
        let socket = create_socket()?;

        let family_id = resolve_taskstats_family(&socket, signaller)?;

        let cpu_count = *CPU_CORES;
        if cpu_count == 0 {
            return Err(ProcParserError::NetLinkError(
                "cannot register TASKSTATS with zero CPUs".to_string(),
            ));
        }
        let cpu_mask = if cpu_count == 1 {
            "0".to_string()
        } else {
            format!("0-{}", cpu_count - 1)
        };
        let mut cpu_list = cpu_mask.into_bytes();
        cpu_list.push(0);
        register_exit_events(&socket, family_id, &cpu_list)?;
        wait_for_registration_ack(&socket, family_id, &message_pool, transmitter)?;
        println!("[TASKSTATS] Family ID: {}", family_id,);
        println!("[TASKSTATS] Registering CPUs: {}", *CPU_CORES,);

        Ok(Self {
            socket,
            family_id,
            cpu_list,
        })
    }

    pub fn socket(&self) -> &OwnedFd {
        &self.socket
    }

    pub fn listen(
        self,
        signaller: Arc<AtomicBool>,
        message_pool: MessagePool<CpuPIDMetrics>,
        transmitter: Sender<Arc<RwLock<CpuPIDMetrics>>>,
    ) -> Result<JoinHandle<()>> {
        const POLL_TIMEOUT: Timespec = Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000, // 100 milliseconds
        };
        let thread_handle = thread::Builder::new()
            .name("NetLinkTaskStatsThread".to_string())
            .spawn(move || {
                let listener = self;
                let socket = listener.socket();
                let family_id = listener.family_id;
                let mut buffer = [0u8; 65536];
                while !signaller.load(Ordering::Relaxed) {
                    let mut poll_fds = [PollFd::new(&socket, PollFlags::IN)];

                    match poll(&mut poll_fds, Some(&POLL_TIMEOUT)) {
                        Ok(0) => {
                            // An infinite timeout should not normally return zero.
                            continue;
                        }

                        Ok(_) => {}
                        Err(Errno::INTR) => {
                            // SIGINT or SIGTERM interrupted poll. Recheck the
                            // shutdown flag at the top of the loop.
                            continue;
                        }
                        Err(error) => {
                            println!("[TASKSTATS] Failed to poll Netlink socket: {error}");
                            break;
                        }
                    }
                    if signaller.load(Ordering::Relaxed) {
                        break;
                    }
                    let events = poll_fds[0].revents();
                    if events.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
                        println!("[TASKSTATS] Netlink socket poll error: {events:?}");
                        break;
                    }
                    if !events.contains(PollFlags::IN) {
                        continue;
                    }
                    let len = match receive(&socket, &mut buffer) {
                        Ok(len) => len,
                        Err(Errno::INTR) => {
                            continue;
                        }
                        Err(Errno::NOBUFS) => {
                            eprintln!("[TASKSTATS] Events lost: socket queue overflow");
                            continue;
                        }
                        Err(Errno::MSGSIZE) => {
                            println!("[TASKSTATS] Datagram truncated");
                            continue;
                        }
                        Err(error) => {
                            println!("[TASKSTATS] Netlink receive failed: {error}");
                            break;
                        }
                    };
                    match Self::process_datagram(
                        family_id,
                        &buffer[..len],
                        &message_pool,
                        &transmitter,
                    ) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => eprintln!("[TASKSTATS] Failed to process datagram: {error}"),
                    }
                }
                println!("[TASKSTATS] Listener stopped");
            })
            .map_err(|error| {
                ProcParserError::ThreadSpawningError(format!(
                    "NetLinkTaskStatsThread failed: {error}"
                ))
            })?;

        Ok(thread_handle)
    }

    fn process_datagram(
        family_id: u16,
        buffer: &[u8],
        message_pool: &MessagePool<CpuPIDMetrics>,
        transmitter: &Sender<Arc<RwLock<CpuPIDMetrics>>>,
    ) -> Result<bool> {
        for message in Messages::new(buffer) {
            match message.kind {
                NLMSG_ERROR => {
                    if message.payload.len() < 4 {
                        return Err(ProcParserError::NetLinkError(
                            "truncated Netlink error message".to_string(),
                        ));
                    }

                    if let Err(error) = check_netlink_error(message.payload) {
                        let operation = match message.sequence {
                            1 => "TASKSTATS family resolution",
                            2 => "TASKSTATS CPU-mask registration",
                            3 => "TASKSTATS CPU-mask deregistration",
                            _ => "unknown TASKSTATS request",
                        };

                        return Err(ProcParserError::NetLinkError(format!(
                            "{operation} failed: {error}"
                        )));
                    }

                    if message.sequence == 2 {
                        println!("[TASKSTATS] Registration acknowledged");
                    }
                }

                NLMSG_OVERRUN => {
                    eprintln!("[TASKSTATS] Netlink overrun");
                }

                kind if kind == family_id => {
                    if !process_taskstats_message(message.payload, message_pool, transmitter) {
                        return Ok(false);
                    }
                }

                _ => {}
            }
        }

        Ok(true)
    }
}

impl Drop for TaskStatsListener {
    fn drop(&mut self) {
        // Best-effort deregistration.
        let _ = send_request(
            &self.socket,
            self.family_id,
            TASKSTATS_CMD_GET,
            1,
            NLM_F_REQUEST,
            3,
            TASKSTATS_CMD_ATTR_DEREGISTER_CPUMASK,
            &self.cpu_list,
        );
    }
}
