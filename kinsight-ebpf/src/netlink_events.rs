use super::utils::{align4, read_u16, read_u32, write_u16, write_u32};
use kinsight_common::ProcParserError;
use kinsight_common::Result;
use kinsight_writer::PIDActions;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::net::{
    self, AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType,
    netlink::{self, SocketAddrNetlink},
};
use rustix::time::Timespec;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;

// ============================================================
// Kernel UAPI constants
// ============================================================

const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const PROC_CN_MCAST_LISTEN: u32 = 1;

// https://github.com/torvalds/linux/blob/master/include/uapi/linux/cn_proc.h
const PROC_EVENT_NONE: u32 = 0;
const PROC_EVENT_FORK: u32 = 0x00000001;
const PROC_EVENT_EXEC: u32 = 0x00000002;
const PROC_EVENT_EXIT: u32 = 0x80000000;
const PROC_NONZERO_EXIT: u32 = 0x20000000;
const PROC_COREDUMP_EXIT: u32 = 0x40000000;

const NLMSG_HDR_LEN: usize = 16;
const CNMSG_HDR_LEN: usize = 20;
const PROC_EVENT_HDR_LEN: usize = 16;

fn create_socket() -> Result<OwnedFd> {
    let socket = net::socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC,
        Some(netlink::CONNECTOR),
    )
    .map_err(|_| {
        ProcParserError::NetLinkError("[NETLINK] NetLink Socket subscription Error".to_string())
    })?;
    // Port ID = 0: kernel assigns an available local port ID.
    // Groups = 1: subscribe to process connector multicast group.
    let local_addr = SocketAddrNetlink::new(0, CN_IDX_PROC);
    net::bind(&socket, &local_addr).map_err(|_| {
        ProcParserError::NetLinkError("[NETLINK] NetLink Socket binding Error".to_string())
    })?;
    Ok(socket)
}

// ============================================================
// Subscribe to kernel process events
// ============================================================

fn subscribe(socket: &OwnedFd) -> bool {
    // nlmsghdr = 16 bytes
    // cn_msg   = 20 bytes
    // proc_input = 8 bytes
    let mut message = [0u8; 44];
    let message_len = message.len() as u32;
    // Netlink header
    write_u32(&mut message, 0, message_len);
    write_u16(&mut message, 4, NLMSG_DONE);
    // Connector header
    write_u32(&mut message, 16, CN_IDX_PROC);
    write_u32(&mut message, 20, CN_VAL_PROC);
    // Connector payload length
    write_u16(&mut message, 32, 8);
    // struct proc_input.mcast_op
    write_u32(&mut message, 36, PROC_CN_MCAST_LISTEN);
    // struct proc_input.event_type
    write_u32(
        &mut message,
        40,
        PROC_EVENT_FORK
            | PROC_EVENT_EXEC
            | PROC_EVENT_EXIT
            | PROC_NONZERO_EXIT
            | PROC_COREDUMP_EXIT,
    );

    // Destination port ID = 0 means kernel.
    let kernel_addr = SocketAddrNetlink::new(0, 0);
    match net::sendto(socket, &message, SendFlags::empty(), &kernel_addr).map_err(|_| {
        ProcParserError::NetLinkError(
            "[NETLINK] Netlink Socket subscrption Message sending error".to_string(),
        )
    }) {
        Ok(_) => true,
        Err(_) => false,
    }
}

// ============================================================
// Process individual kernel events
// ============================================================

fn process_event(event: &[u8], transmitter: &Sender<PIDActions>) {
    if event.len() < PROC_EVENT_HDR_LEN {
        return;
    }

    let event_type = read_u32(event, 0);
    // let cpu = read_u32(event, 4);
    // let timestamp_ns = read_u64(event, 8);

    match event_type {
        PROC_EVENT_NONE if event.len() >= 20 => {
            let error = read_u32(event, 16);

            if error != 0 {
                let err_no = Errno::from_raw_os_error(error as i32);
                println!("[NETLINK] Event Match Error Number: {}", err_no);
            } else {
                println!("[NETLINK] Subscription acknowledged");
            }
        }

        PROC_EVENT_FORK if event.len() >= 32 => {
            let child_pid = read_u32(event, 24);
            let child_tgid = read_u32(event, 28);

            if child_pid == child_tgid {
                let add_msg = PIDActions::Add(child_pid as u64);
                transmitter.send(add_msg).unwrap();
            }
        }
        PROC_EVENT_EXEC if event.len() >= 24 => {
            let pid = read_u32(event, 16);
            let add_msg = PIDActions::Update(pid as u64);
            transmitter.send(add_msg).unwrap();
        }

        PROC_EVENT_EXIT if event.len() >= 40 => {
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);

            if pid == tgid {
                let remove_msg = PIDActions::Remove(tgid as u64);
                transmitter.send(remove_msg).unwrap();
            }
        }

        PROC_NONZERO_EXIT if event.len() >= 40 => {
            // PROC_EVENT_NONZERO_EXIT uses struct exit_proc_event.
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);

            if pid == tgid {
                let remove_msg = PIDActions::Remove(tgid as u64);
                transmitter.send(remove_msg).unwrap();
            }
        }

        PROC_COREDUMP_EXIT if event.len() >= 32 => {
            // PROC_EVENT_COREDUMP uses struct coredump_proc_event.
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);

            if pid == tgid {
                let remove_msg = PIDActions::Remove(tgid as u64);
                transmitter.send(remove_msg).unwrap();
            }
        }
        _ => {}
    }
}

fn parse_messages(buffer: &[u8], transmitter: &Sender<PIDActions>) {
    let mut offset = 0;
    while offset + NLMSG_HDR_LEN <= buffer.len() {
        let message_len = read_u32(buffer, offset) as usize;
        let message_type = read_u16(buffer, offset + 4);

        if message_len < NLMSG_HDR_LEN || message_len > buffer.len() - offset {
            break;
        }

        let payload = &buffer[offset + NLMSG_HDR_LEN..offset + message_len];
        if message_type == NLMSG_ERROR {
            if payload.len() >= 4 {
                let error = read_u32(payload, 0) as i32;

                if error < 0 {
                    let er_no = Errno::from_raw_os_error(error);
                    println!("[NETLINK] Event Message prsing Error Number: {er_no}");
                }
            }
        } else if payload.len() >= CNMSG_HDR_LEN {
            let idx = read_u32(payload, 0);
            let val = read_u32(payload, 4);
            let data_len = read_u16(payload, 16) as usize;

            if idx == CN_IDX_PROC && val == CN_VAL_PROC && CNMSG_HDR_LEN + data_len <= payload.len()
            {
                let event = &payload[CNMSG_HDR_LEN..CNMSG_HDR_LEN + data_len];
                process_event(event, &transmitter);
            }
        }
        // NLMSG_ALIGN: align to the next 4-byte boundary.
        offset += align4(message_len);
    }
}

pub fn netlink_events_loop(
    signaller: Arc<AtomicBool>,
    transmitter: &Sender<PIDActions>,
) -> Result<JoinHandle<()>> {
    let thread_builder = thread::Builder::new().name("NetLinkEventsThread".to_string());
    let socket = create_socket()?;
    // subscription is sucessful then only you go ahead
    let subscirption_response = subscribe(&socket);

    if subscirption_response {
        // Single allocation, reused for every receive.
        let mut buffer = [0u8; 65536];
        let transmitter_clone = transmitter.clone();
        let thread_handle = thread_builder
            .spawn(move || {
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                let mut fds = [PollFd::new(&socket, PollFlags::IN)];

                while !signaller.load(Ordering::Relaxed) {
                    match poll(&mut fds, Some(&timeout)) {
                        Ok(0) | Err(Errno::INTR) => continue,
                        Ok(_) => {}
                        Err(error) => {
                            eprintln!("[NETLINK] poll failed: {error}");
                            break;
                        }
                    }

                    if signaller.load(Ordering::Relaxed) {
                        break;
                    }

                    let events = fds[0].revents();
                    if events.intersects(PollFlags::HUP | PollFlags::NVAL) {
                        break;
                    }
                    if !events.intersects(PollFlags::IN | PollFlags::ERR) {
                        continue;
                    }

                    match net::recv(
                        &socket,
                        &mut buffer[..],
                        RecvFlags::TRUNC | RecvFlags::DONTWAIT,
                    ) {
                        Ok((copied, received)) if received <= copied => {
                            parse_messages(&buffer[..copied], &transmitter_clone);
                        }
                        Ok(_) | Err(Errno::AGAIN | Errno::INTR | Errno::NOBUFS) => continue,
                        Err(error) => {
                            eprintln!("[NETLINK] receive failed: {error}");
                            break;
                        }
                    }
                }
            })
            .map_err(|error| {
                ProcParserError::ThreadSpawningError(format!("NetLinkEventsThread failed: {error}"))
            })?;
        Ok(thread_handle)
    } else {
        Err(ProcParserError::NetLinkError(
            "truncated Netlink Event Subscription error message".to_string(),
        ))
    }
}
