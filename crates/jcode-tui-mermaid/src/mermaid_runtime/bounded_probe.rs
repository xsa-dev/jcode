//! A synchronous capability query which never leaves a reader behind.
use std::{
    io::{self, IsTerminal, Write},
    os::fd::{AsRawFd, RawFd},
    time::{Duration, Instant},
};

use ratatui_image::picker::{
    ProtocolType,
    cap_parser::{Parser, QueryStdioOptions, Response},
};

pub(super) fn detect_protocol(
    timeout: Duration,
    is_tmux: bool,
) -> io::Result<Option<ProtocolType>> {
    let input = io::stdin();
    let output = io::stdout();
    if !input.is_terminal() || !output.is_terminal() {
        return Ok(None);
    }
    let mut output = output.lock();
    probe_fd(input.as_raw_fd(), timeout, is_tmux, |query| {
        output.write_all(query)?;
        output.flush()
    })
}

/// Owns only the terminal attributes, not the descriptor or crossterm's global
/// raw-mode bookkeeping. TCSANOW deliberately preserves queued input.
struct TerminalMode {
    fd: RawFd,
    original: libc::termios,
}

impl TerminalMode {
    fn raw(fd: RawFd) -> io::Result<Self> {
        let mut original = std::mem::MaybeUninit::uninit();
        // SAFETY: tcgetattr initializes the supplied termios on success.
        if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = unsafe { original.assume_init() };
        let mut raw = original;
        // SAFETY: raw is an initialized termios and fd is borrowed throughout.
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        // SAFETY: the owner keeps fd open until after this guard is dropped.
        while unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.original) } != 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
    }
}

fn readable(fd: RawFd, millis: i32) -> io::Result<bool> {
    let mut event = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: event points to one initialized pollfd.
    let result = unsafe { libc::poll(&mut event, 1, millis) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if event.revents & libc::POLLNVAL != 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    Ok(result > 0 && event.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0)
}

fn probe_fd(
    fd: RawFd,
    timeout: Duration,
    is_tmux: bool,
    emit: impl FnOnce(&[u8]) -> io::Result<()>,
) -> io::Result<Option<ProtocolType>> {
    let start = Instant::now();
    if timeout.is_zero() || readable(fd, 0)? {
        return Ok(None);
    }
    let _mode = TerminalMode::raw(fd)?;
    // Canonical input may not become readable until raw mode is enabled.
    if readable(fd, 0)? {
        return Ok(None);
    }
    let mut options = QueryStdioOptions::default();
    options.timeout = timeout;
    emit(Parser::query(is_tmux, options).as_bytes())?;
    let mut parser = Parser::new();
    let mut protocol = None;
    loop {
        let Some(remaining) = timeout.checked_sub(start.elapsed()) else {
            return Ok(None);
        };
        if remaining.is_zero() {
            return Ok(None);
        }
        let millis = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32;
        match readable(fd, millis) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
            Ok(false) => continue,
            Ok(true) => {}
        }
        // One byte at a time avoids consuming keys queued after the final DSR.
        let mut byte = 0u8;
        // SAFETY: byte is writable for exactly one byte and fd is borrowed.
        let count = unsafe { libc::read(fd, (&mut byte as *mut u8).cast(), 1) };
        if count < 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(error);
        }
        if count == 0 {
            return Ok(None);
        }
        for response in parser.push(char::from(byte)) {
            match response {
                Response::Kitty => protocol = Some(ProtocolType::Kitty),
                Response::Sixel if protocol.is_none() => protocol = Some(ProtocolType::Sixel),
                Response::Status => return Ok(protocol),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Read, os::fd::FromRawFd, thread};

    fn pty() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: output pointers are valid; null arguments request defaults.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        // SAFETY: openpty returned two new owned descriptors.
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
    }

    fn attrs(fd: RawFd) -> libc::termios {
        let mut value = std::mem::MaybeUninit::uninit();
        assert_eq!(unsafe { libc::tcgetattr(fd, value.as_mut_ptr()) }, 0);
        unsafe { value.assume_init() }
    }

    fn assert_mode(fd: RawFd, before: &libc::termios) {
        let after = attrs(fd);
        assert_eq!(after.c_iflag, before.c_iflag);
        assert_eq!(after.c_oflag, before.c_oflag);
        assert_eq!(after.c_cflag, before.c_cflag);
        assert_eq!(after.c_lflag, before.c_lflag);
        assert_eq!(after.c_cc, before.c_cc);
    }

    fn response(fragments: &'static [&'static [u8]]) -> Option<ProtocolType> {
        let (master, slave) = pty();
        let before = attrs(slave.as_raw_fd());
        let mut writer = None;
        let result = probe_fd(slave.as_raw_fd(), Duration::from_secs(1), false, |query| {
            let mut reader = master.try_clone()?;
            let mut output = slave.try_clone()?;
            output.write_all(query)?;
            let mut actual = vec![0; query.len()];
            reader.read_exact(&mut actual)?;
            assert_eq!(actual, query);
            let writer_fd = master.try_clone()?;
            writer = Some(thread::spawn(move || {
                let mut writer = writer_fd;
                for fragment in fragments {
                    writer.write_all(fragment).unwrap();
                    thread::sleep(Duration::from_millis(2));
                }
            }));
            Ok(())
        })
        .unwrap();
        writer.unwrap().join().unwrap();
        assert_mode(slave.as_raw_fd(), &before);
        result
    }

    #[test]
    fn sixel_does_not_require_cell_size() {
        assert_eq!(
            response(&[b"\x1b[?64;4c\x1b[0n"]),
            Some(ProtocolType::Sixel)
        );
    }

    #[test]
    fn fragmented_kitty_wins_over_sixel_in_either_order() {
        assert_eq!(
            response(&[b"\x1b[?64;4c\x1b_G", b"i=31;O", b"K\x1b", b"\\\x1b[0n"]),
            Some(ProtocolType::Kitty)
        );
        assert_eq!(
            response(&[b"\x1b_Gi=31;OK\x1b\\", b"\x1b[?64;", b"4c\x1b[0n"]),
            Some(ProtocolType::Kitty)
        );
    }

    #[test]
    fn silent_timeout_restores_mode_and_leaves_later_keys() {
        let (mut master, mut slave) = pty();
        let before = attrs(slave.as_raw_fd());
        let start = Instant::now();
        assert_eq!(
            probe_fd(slave.as_raw_fd(), Duration::from_millis(40), false, |_| Ok(
                ()
            ))
            .unwrap(),
            None
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_mode(slave.as_raw_fd(), &before);
        master.write_all(b"later\n").unwrap();
        assert!(readable(slave.as_raw_fd(), 1000).unwrap());
        let mut keys = [0; 6];
        slave.read_exact(&mut keys).unwrap();
        assert_eq!(&keys, b"later\n");
    }

    #[test]
    fn unrelated_bytes_do_not_extend_deadline() {
        let (mut master, slave) = pty();
        let start = Instant::now();
        let mut writer = None;
        let result = probe_fd(slave.as_raw_fd(), Duration::from_millis(50), false, |_| {
            writer = Some(thread::spawn(move || {
                for _ in 0..30 {
                    master.write_all(b"x").unwrap();
                    thread::sleep(Duration::from_millis(5));
                }
            }));
            Ok(())
        })
        .unwrap();
        assert_eq!(result, None);
        assert!(start.elapsed() < Duration::from_millis(140));
        writer.unwrap().join().unwrap();
    }

    #[test]
    fn pending_canonical_input_skips_query_without_eating_it() {
        let (mut master, mut slave) = pty();
        master.write_all(b"key\n").unwrap();
        assert!(readable(slave.as_raw_fd(), 1000).unwrap());
        let before = attrs(slave.as_raw_fd());
        assert_eq!(
            probe_fd(
                slave.as_raw_fd(),
                Duration::from_millis(50),
                false,
                |_| panic!("must not emit query")
            )
            .unwrap(),
            None
        );
        assert_mode(slave.as_raw_fd(), &before);
        let mut keys = [0; 4];
        slave.read_exact(&mut keys).unwrap();
        assert_eq!(&keys, b"key\n");
    }

    #[test]
    fn already_raw_mode_is_preserved_and_status_leaves_trailing_key() {
        let (mut master, mut slave) = pty();
        let _raw = TerminalMode::raw(slave.as_raw_fd()).unwrap();
        let before = attrs(slave.as_raw_fd());
        assert_eq!(
            probe_fd(slave.as_raw_fd(), Duration::from_secs(1), false, |_| {
                master.write_all(b"\x1b[?64;4c\x1b[0nZ")
            })
            .unwrap(),
            Some(ProtocolType::Sixel)
        );
        assert_mode(slave.as_raw_fd(), &before);
        assert!(readable(slave.as_raw_fd(), 1000).unwrap());
        let mut key = [0];
        slave.read_exact(&mut key).unwrap();
        assert_eq!(&key, b"Z");
    }

    #[test]
    fn incomplete_response_at_deadline_returns_no_protocol() {
        let (mut master, slave) = pty();
        assert_eq!(
            probe_fd(slave.as_raw_fd(), Duration::from_millis(30), false, |_| {
                master.write_all(b"\x1b[?64;4c")
            })
            .unwrap(),
            None
        );
    }

    #[test]
    fn emit_failure_also_restores_mode() {
        let (_master, slave) = pty();
        let before = attrs(slave.as_raw_fd());
        assert!(
            probe_fd(slave.as_raw_fd(), Duration::from_millis(50), true, |_| Err(
                io::Error::other("emit failed")
            ))
            .is_err()
        );
        assert_mode(slave.as_raw_fd(), &before);
    }
}
