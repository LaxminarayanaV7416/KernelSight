use rustix::fd::OwnedFd;
use rustix::io::{Errno, Result};

use rustix::net::{
    self,
    netlink::{self, SocketAddrNetlink},
    AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType,
};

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

// ============================================================
// Binary parsing utilities
// ============================================================

#[inline(always)]
fn read_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_ne_bytes(buf[offset..offset + 2].try_into().unwrap())
}

#[inline(always)]
fn read_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap())
}

#[inline(always)]
fn read_u64(buf: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(buf[offset..offset + 8].try_into().unwrap())
}

#[inline(always)]
fn write_u16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_ne_bytes());
}

#[inline(always)]
fn write_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

// ============================================================
// Create Netlink socket
// ============================================================

fn create_socket() -> Result<OwnedFd> {
    let socket = net::socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC,
        Some(netlink::CONNECTOR),
    )?;

    // Port ID = 0: kernel assigns an available local port ID.
    // Groups = 1: subscribe to process connector multicast group.
    let local_addr = SocketAddrNetlink::new(0, CN_IDX_PROC);

    net::bind(&socket, &local_addr)?;

    Ok(socket)
}

// ============================================================
// Subscribe to kernel process events
// ============================================================

fn subscribe(socket: &OwnedFd) -> Result<()> {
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

    net::sendto(socket, &message, SendFlags::empty(), &kernel_addr)?;

    Ok(())
}

// ============================================================
// Process individual kernel events
// ============================================================

fn process_event(event: &[u8]) -> Result<()> {
    if event.len() < PROC_EVENT_HDR_LEN {
        return Ok(());
    }

    let event_type = read_u32(event, 0);
    let cpu = read_u32(event, 4);
    let timestamp_ns = read_u64(event, 8);

    match event_type {
        PROC_EVENT_NONE if event.len() >= 20 => {
            let error = read_u32(event, 16);

            if error != 0 {
                return Err(Errno::from_raw_os_error(error as i32));
            }

            println!("[NETLINK] Subscription acknowledged");
        }

        PROC_EVENT_FORK if event.len() >= 32 => {
            let parent_pid = read_u32(event, 16);
            let parent_tgid = read_u32(event, 20);

            let child_pid = read_u32(event, 24);
            let child_tgid = read_u32(event, 28);

            if child_pid == child_tgid {
                println!(
                    "[PROCESS CREATED] PID={} PPID={} CPU={} TS={}",
                    child_pid, parent_tgid, cpu, timestamp_ns,
                );
            } else {
                println!(
                    "[THREAD CREATED] TID={} TGID={} ParentTID={}",
                    child_pid, child_tgid, parent_pid,
                );
            }
        }

        PROC_EVENT_EXEC if event.len() >= 24 => {
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);

            println!(
                "[PROCESS EXEC] PID={} TGID={} CPU={} TS={}",
                pid, tgid, cpu, timestamp_ns,
            );
        }

        PROC_EVENT_EXIT if event.len() >= 40 => {
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);
            let exit_code = read_u32(event, 24);
            let exit_signal = read_u32(event, 28);
            let parent_pid = read_u32(event, 32);
            let parent_tgid = read_u32(event, 36);

            if pid == tgid {
                println!(
                    "[LEADER EXITED] PID={} PPID={} Code={} Signal={} CPU={} TS={}",
                    tgid, parent_tgid, exit_code, exit_signal, cpu, timestamp_ns,
                );
            } else {
                println!(
                    "[THREAD EXITED] TID={} TGID={} ParentTID={} ParentTGID={} \
                     Code={} Signal={} CPU={} TS={}",
                    pid, tgid, parent_pid, parent_tgid, exit_code, exit_signal, cpu, timestamp_ns,
                );
            }
        }

        PROC_NONZERO_EXIT if event.len() >= 40 => {
            // PROC_EVENT_NONZERO_EXIT uses struct exit_proc_event.
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);
            let exit_code = read_u32(event, 24);
            let exit_signal = read_u32(event, 28);
            let parent_pid = read_u32(event, 32);
            let parent_tgid = read_u32(event, 36);

            if pid == tgid {
                println!(
                    "[PROCESS NONZERO EXIT] PID={} PPID={} Code={} Signal={} CPU={} TS={}",
                    tgid, parent_tgid, exit_code, exit_signal, cpu, timestamp_ns,
                );
            } else {
                println!(
                    "[THREAD NONZERO EXIT] TID={} TGID={} ParentTID={} ParentTGID={} \
                     Code={} Signal={} CPU={} TS={}",
                    pid, tgid, parent_pid, parent_tgid, exit_code, exit_signal, cpu, timestamp_ns,
                );
            }
        }

        PROC_COREDUMP_EXIT if event.len() >= 32 => {
            // PROC_EVENT_COREDUMP uses struct coredump_proc_event.
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);
            let parent_pid = read_u32(event, 24);
            let parent_tgid = read_u32(event, 28);

            if pid == tgid {
                println!(
                    "[PROCESS COREDUMP] PID={} PPID={} CPU={} TS={}",
                    tgid, parent_tgid, cpu, timestamp_ns,
                );
            } else {
                println!(
                    "[THREAD COREDUMP] TID={} TGID={} ParentTID={} ParentTGID={} \
                     CPU={} TS={}",
                    pid, tgid, parent_pid, parent_tgid, cpu, timestamp_ns,
                );
            }
        }

        // PROC_COREDUMP_EXIT if event.len() >=
        _ => {}
    }

    Ok(())
}

// ============================================================
// Parse received Netlink datagram
// ============================================================

fn parse_messages(buffer: &[u8]) -> Result<()> {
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
                    return Err(Errno::from_raw_os_error(-error));
                }
            }
        } else if payload.len() >= CNMSG_HDR_LEN {
            let idx = read_u32(payload, 0);
            let val = read_u32(payload, 4);
            let data_len = read_u16(payload, 16) as usize;

            if idx == CN_IDX_PROC && val == CN_VAL_PROC && CNMSG_HDR_LEN + data_len <= payload.len()
            {
                let event = &payload[CNMSG_HDR_LEN..CNMSG_HDR_LEN + data_len];

                process_event(event)?;
            }
        }

        // NLMSG_ALIGN: align to the next 4-byte boundary.
        offset += (message_len + 3) & !3;
    }

    Ok(())
}

// ============================================================
// Event loop
// ============================================================

fn main() -> Result<()> {
    let socket = create_socket()?;

    subscribe(&socket)?;

    // Single allocation, reused for every receive.
    let mut buffer = [0u8; 65536];

    println!("Listening for Linux process events...");

    loop {
        match net::recv(&socket, &mut buffer[..], RecvFlags::TRUNC) {
            Ok((copied, received)) => {
                if received > copied {
                    eprintln!("Netlink datagram truncated");
                    continue;
                }

                parse_messages(&buffer[..copied])?;
            }

            Err(Errno::INTR) => continue,

            Err(Errno::NOBUFS) => {
                eprintln!("Netlink event loss detected");

                // KernelInsight:
                // Trigger process registry reconciliation.

                continue;
            }

            Err(error) => return Err(error),
        }
    }
}
