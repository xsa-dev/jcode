//! A synchronous capability query which never leaves a reader behind.
use std::{
    io::{self, IsTerminal, Write},
    os::fd::{AsFd, BorrowedFd},
    time::{Duration, Instant},
};

use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::termios::{SetArg, SpecialCharacterIndices, Termios, cfmakeraw, tcgetattr, tcsetattr},
    unistd::read,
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
    probe_fd(input.as_fd(), timeout, is_tmux, |query| {
        output.write_all(query)?;
        output.flush()
    })
}

/// Owns only the terminal attributes, not the descriptor or crossterm's global
/// raw-mode bookkeeping. TCSANOW deliberately preserves queued input.
struct TerminalMode<'fd> {
    fd: BorrowedFd<'fd>,
    original: Termios,
}

impl<'fd> TerminalMode<'fd> {
    fn raw(fd: BorrowedFd<'fd>) -> io::Result<Self> {
        let original = tcgetattr(fd)?;
        let mut raw = original.clone();
        cfmakeraw(&mut raw);
        raw.control_chars[SpecialCharacterIndices::VMIN as usize] = 0;
        raw.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
        tcsetattr(fd, SetArg::TCSANOW, &raw)?;
        Ok(Self { fd, original })
    }
}

impl Drop for TerminalMode<'_> {
    fn drop(&mut self) {
        while tcsetattr(self.fd, SetArg::TCSANOW, &self.original) == Err(Errno::EINTR) {}
    }
}

fn readable(fd: BorrowedFd<'_>, millis: i32) -> io::Result<bool> {
    let mut events = [PollFd::new(fd, PollFlags::POLLIN)];
    let timeout = PollTimeout::try_from(millis).expect("bounded poll timeout");
    let result = poll(&mut events, timeout)?;
    let revents = events[0].revents().unwrap_or_else(PollFlags::empty);
    if revents.contains(PollFlags::POLLNVAL) {
        return Err(Errno::EBADF.into());
    }
    Ok(result > 0
        && revents.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR))
}

fn probe_fd(
    fd: BorrowedFd<'_>,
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
        let mut byte = [0u8];
        match read(fd, &mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(Errno::EINTR | Errno::EAGAIN) => continue,
            Err(error) => return Err(error.into()),
        }
        for response in parser.push(char::from(byte[0])) {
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
    use std::{fs::File, io::Read, thread};

    fn pty() -> (File, File) {
        let pty = nix::pty::openpty(None, None).unwrap();
        (File::from(pty.master), File::from(pty.slave))
    }

    fn attrs(fd: BorrowedFd<'_>) -> Termios {
        tcgetattr(fd).unwrap()
    }

    fn assert_mode(fd: BorrowedFd<'_>, before: &Termios) {
        assert_eq!(&attrs(fd), before);
    }

    fn response(fragments: &'static [&'static [u8]]) -> Option<ProtocolType> {
        let (master, slave) = pty();
        let before = attrs(slave.as_fd());
        let mut writer = None;
        let result = probe_fd(slave.as_fd(), Duration::from_secs(1), false, |query| {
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
        assert_mode(slave.as_fd(), &before);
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
        let before = attrs(slave.as_fd());
        let start = Instant::now();
        assert_eq!(
            probe_fd(slave.as_fd(), Duration::from_millis(40), false, |_| Ok(())).unwrap(),
            None
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_mode(slave.as_fd(), &before);
        master.write_all(b"later\n").unwrap();
        assert!(readable(slave.as_fd(), 1000).unwrap());
        let mut keys = [0; 6];
        slave.read_exact(&mut keys).unwrap();
        assert_eq!(&keys, b"later\n");
    }

    #[test]
    fn unrelated_bytes_do_not_extend_deadline() {
        let (mut master, slave) = pty();
        let start = Instant::now();
        let mut writer = None;
        let result = probe_fd(slave.as_fd(), Duration::from_millis(50), false, |_| {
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
        assert!(readable(slave.as_fd(), 1000).unwrap());
        let before = attrs(slave.as_fd());
        assert_eq!(
            probe_fd(slave.as_fd(), Duration::from_millis(50), false, |_| panic!(
                "must not emit query"
            ))
            .unwrap(),
            None
        );
        assert_mode(slave.as_fd(), &before);
        let mut keys = [0; 4];
        slave.read_exact(&mut keys).unwrap();
        assert_eq!(&keys, b"key\n");
    }

    #[test]
    fn already_raw_mode_is_preserved_and_status_leaves_trailing_key() {
        let (mut master, slave) = pty();
        let _raw = TerminalMode::raw(slave.as_fd()).unwrap();
        let before = attrs(slave.as_fd());
        assert_eq!(
            probe_fd(slave.as_fd(), Duration::from_secs(1), false, |_| {
                master.write_all(b"\x1b[?64;4c\x1b[0nZ")
            })
            .unwrap(),
            Some(ProtocolType::Sixel)
        );
        assert_mode(slave.as_fd(), &before);
        assert!(readable(slave.as_fd(), 1000).unwrap());
        let mut key = [0];
        (&slave).read_exact(&mut key).unwrap();
        assert_eq!(&key, b"Z");
    }

    #[test]
    fn incomplete_response_at_deadline_returns_no_protocol() {
        let (mut master, slave) = pty();
        assert_eq!(
            probe_fd(slave.as_fd(), Duration::from_millis(30), false, |_| {
                master.write_all(b"\x1b[?64;4c")
            })
            .unwrap(),
            None
        );
    }

    #[test]
    fn emit_failure_also_restores_mode() {
        let (_master, slave) = pty();
        let before = attrs(slave.as_fd());
        assert!(
            probe_fd(slave.as_fd(), Duration::from_millis(50), true, |_| Err(
                io::Error::other("emit failed")
            ))
            .is_err()
        );
        assert_mode(slave.as_fd(), &before);
    }
}
