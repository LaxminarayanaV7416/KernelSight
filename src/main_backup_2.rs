// use kinsight_common::ProcParserError;
// use kinsight_common::Result;
// use kinsight_common::config::Config;
// use kinsight_common::utils::signal_handler;
// use kinsight_common::{CPU_CORES, CPU_HZ};
// use kinsight_parser::procfs_metrics_collector;
// use kinsight_writer::MessagePool;
// use std::sync::Arc;
// use std::sync::LazyLock;
// use std::sync::RwLock;
// use std::sync::atomic::AtomicBool;
// use std::sync::atomic::Ordering;
// use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
// use std::thread;
// use std::time::Duration;
//
// const PATH: &str = "/home/lax/Documents/perf_insight_lite/proc-parser/src/config.toml";
// static CONFIG: LazyLock<Box<Config>> = LazyLock::new(|| {
//     let content = std::fs::read_to_string(PATH)
//         .map_err(|err| ProcParserError::FileReadError(err.to_string()))
//         .unwrap_or_else(|e| panic!("Config error: {e:?}"));
//
//     let parsed: Config = basic_toml::from_str(&content)
//         .map_err(|err| ProcParserError::FileDoesntExistError(err.to_string())) // or your variant
//         .unwrap_or_else(|e| panic!("Config error: {e:?}"));
//
//     Box::new(parsed)
// });
//
// fn main() -> Result<()> {
//     let signaller: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
//     signal_handler(&signaller);
//     println!(
//         "Available CPU Cores are {} and runnin at clock speed {} per second",
//         *CPU_CORES, *CPU_HZ
//     );
//     // println!("{:?}", *config);
//     let threads = procfs_metrics_collector(
//         //&CONFIG.heart_beat,
//         signaller,
//     );
//     threads?.join().unwrap();
//     Ok(())
// }
//
// // #[derive(Debug, Default)]
// // struct Message {
// //     id: u64,
// // }
// //
// // fn main() -> Result<()> {
// //     let signaller: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
// //     signal_handler(&signaller);
// //     let (transmitter_writer, receiver_writer): (
// //         Sender<Arc<RwLock<Message>>>,
// //         Receiver<Arc<RwLock<Message>>>,
// //     ) = initiate_mpsc_channel::<Arc<RwLock<Message>>>();
// //     let message_pool: MessagePool<Message> = MessagePool::new(10);
// //     let producer_signaller = Arc::clone(&signaller);
// //     let producer = thread::spawn(move || {
// //         let mut count = 0u64;
// //         while !producer_signaller.load(Ordering::Relaxed) {
// //             let msg = Message { id: count };
// //             message_pool.send_message(transmitter_writer.clone(), msg);
// //             count += 1;
// //             message_pool.debug_count_free_and_busy();
// //             thread::sleep(Duration::from_millis(1000));
// //         }
// //     });
// //     let consumer_signaller = Arc::clone(&signaller);
// //     let consumer = thread::spawn(move || {
// //         while !consumer_signaller.load(Ordering::Relaxed) {
// //             match receiver_writer.recv_timeout(Duration::from_secs(1)) {
// //                 Ok(data) => {
// //                     let guard = data.read();
// //                     println!("Message Recieved = {:?}", guard);
// //                     thread::sleep(Duration::from_millis(1001));
// //                 }
// //                 Err(RecvTimeoutError::Timeout) => {
// //                     // Normal: no message arrived during this interval.
// //                 }
// //                 Err(RecvTimeoutError::Disconnected) => {
// //                     break;
// //                 }
// //             };
// //         }
// //     });
// //     producer.join();
// //     consumer.join();
// //     Ok(())
// // }

use std::io;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;

const PROC_CN_MCAST_LISTEN: u32 = 1;

const PROC_EVENT_NONE: u32 = 0;
const PROC_EVENT_FORK: u32 = 0x00000001;
const PROC_EVENT_EXEC: u32 = 0x00000002;
const PROC_EVENT_EXIT: u32 = 0x80000000;

const NLMSG_HDR_LEN: usize = 16;
const CNMSG_HDR_LEN: usize = 20;

fn read_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap())
}

fn read_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_ne_bytes(buf[offset..offset + 2].try_into().unwrap())
}

fn read_u64(buf: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(buf[offset..offset + 8].try_into().unwrap())
}

fn write_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

fn write_u16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_ne_bytes());
}

fn create_socket() -> io::Result<OwnedFd> {
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_CONNECTOR,
        )
    };

    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    let mut addr: libc::sockaddr_nl = unsafe { zeroed() };

    addr.nl_family = libc::AF_NETLINK as u16;
    addr.nl_pid = 0;
    addr.nl_groups = CN_IDX_PROC;

    let ret = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            &addr as *const _ as *const libc::sockaddr,
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(fd)
}

fn subscribe(fd: &OwnedFd) -> io::Result<()> {
    // nlmsghdr: 16 bytes
    // cn_msg:   20 bytes
    // mcast_op:  4 bytes
    let mut msg = [0u8; 40];

    // Netlink message header
    let len = msg.len() as u32;
    write_u32(&mut msg, 0, len);
    write_u16(&mut msg, 4, libc::NLMSG_DONE as u16);

    // Connector message header
    write_u32(&mut msg, 16, CN_IDX_PROC);
    write_u32(&mut msg, 20, CN_VAL_PROC);
    write_u16(&mut msg, 32, 4);

    // Subscribe to process events
    write_u32(&mut msg, 36, PROC_CN_MCAST_LISTEN);

    let mut kernel: libc::sockaddr_nl = unsafe { zeroed() };
    kernel.nl_family = libc::AF_NETLINK as u16;
    kernel.nl_pid = 0;

    let ret = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            msg.as_ptr().cast(),
            msg.len(),
            0,
            &kernel as *const _ as *const libc::sockaddr,
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

fn process_event(event: &[u8]) -> io::Result<()> {
    if event.len() < 16 {
        return Ok(());
    }

    let what = read_u32(event, 0);
    let cpu = read_u32(event, 4);
    let timestamp_ns = read_u64(event, 8);

    match what {
        PROC_EVENT_NONE if event.len() >= 20 => {
            let err = read_u32(event, 16);

            if err != 0 {
                return Err(io::Error::from_raw_os_error(err as i32));
            }

            println!("Successfully subscribed");
        }

        PROC_EVENT_FORK if event.len() >= 32 => {
            let parent_pid = read_u32(event, 16);
            let parent_tgid = read_u32(event, 20);
            let child_pid = read_u32(event, 24);
            let child_tgid = read_u32(event, 28);

            if child_pid == child_tgid {
                println!(
                    "[CREATED] PID={} PPID={} CPU={} TS={}",
                    child_pid, parent_tgid, cpu, timestamp_ns
                );
            } else {
                println!(
                    "[THREAD CREATED] TID={} PID={} ParentTID={}",
                    child_pid, child_tgid, parent_pid
                );
            }
        }

        PROC_EVENT_EXEC if event.len() >= 24 => {
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);

            println!(
                "[EXEC] PID={} TID={} CPU={} TS={}",
                tgid, pid, cpu, timestamp_ns
            );
        }

        PROC_EVENT_EXIT if event.len() >= 32 => {
            let pid = read_u32(event, 16);
            let tgid = read_u32(event, 20);
            let exit_code = read_u32(event, 24);
            let exit_signal = read_u32(event, 28);

            if pid == tgid {
                println!(
                    "[LEADER EXITED] PID={} Status={} Signal={} TS={}",
                    pid, exit_code, exit_signal, timestamp_ns
                );
            } else {
                println!("[THREAD EXITED] TID={} PID={}", pid, tgid);
            }
        }

        _ => {}
    }

    Ok(())
}

fn parse_messages(buf: &[u8]) -> io::Result<()> {
    let mut offset = 0;

    while offset + NLMSG_HDR_LEN <= buf.len() {
        let msg_len = read_u32(buf, offset) as usize;
        let msg_type = read_u16(buf, offset + 4);

        if msg_len < NLMSG_HDR_LEN || offset + msg_len > buf.len() {
            break;
        }

        let payload = &buf[offset + NLMSG_HDR_LEN..offset + msg_len];

        if msg_type == libc::NLMSG_ERROR as u16 {
            if payload.len() >= 4 {
                let error = read_u32(payload, 0) as i32;

                if error < 0 {
                    return Err(io::Error::from_raw_os_error(-error));
                }
            }
        } else if payload.len() >= CNMSG_HDR_LEN {
            let idx = read_u32(payload, 0);
            let val = read_u32(payload, 4);
            let data_len = read_u16(payload, 16) as usize;

            if idx == CN_IDX_PROC && val == CN_VAL_PROC && CNMSG_HDR_LEN + data_len <= payload.len()
            {
                process_event(&payload[CNMSG_HDR_LEN..CNMSG_HDR_LEN + data_len])?;
            }
        }

        // Netlink messages are aligned to 4 bytes.
        offset += (msg_len + 3) & !3;
    }

    Ok(())
}

fn main() -> io::Result<()> {
    let fd = create_socket()?;
    subscribe(&fd)?;

    // Allocate only once and reuse throughout execution.
    let mut buffer = [0u8; 65536];

    println!("Listening for process lifecycle events...");

    loop {
        let received =
            unsafe { libc::recv(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };

        if received < 0 {
            let err = io::Error::last_os_error();

            match err.raw_os_error() {
                Some(libc::EINTR) => continue,

                Some(libc::ENOBUFS) => {
                    eprintln!("Warning: kernel events were lost");
                    continue;
                }

                _ => return Err(err),
            }
        }

        parse_messages(&buffer[..received as usize])?;
    }
}
