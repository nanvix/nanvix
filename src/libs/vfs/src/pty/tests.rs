// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    pipe::{
        PipeReadOutcome,
        PipeWriteOutcome,
    },
    tests::FORK_TEST_GUARD,
};
use ::sysapi::{
    ffi::c_short,
    poll::{
        poll_errors::POLLHUP,
        poll_flags::{
            POLLIN,
            POLLOUT,
        },
    },
    sys_ioctl::Winsize,
    termios::{
        Termios,
        ECHO,
        ICANON,
        ONLCR,
        VMIN,
    },
};

/// Reads everything that a read of `end` returns now.
fn read_now(end: &PtyEnd) -> Result<PipeReadOutcome, Fat32Error> {
    let mut buf: [u8; 64] = [0; 64];
    let outcome: PipeReadOutcome = end.peek(&mut buf)?;
    if let PipeReadOutcome::Read(n) = outcome {
        assert_eq!(end.consume(n), Ok(n));
    }
    Ok(outcome)
}

/// Reads the bytes that a read of `end` returns now, which must be some.
fn read_bytes(end: &PtyEnd) -> Vec<u8> {
    let mut buf: [u8; 64] = [0; 64];
    match end.peek(&mut buf).expect("peek") {
        PipeReadOutcome::Read(n) => {
            assert_eq!(end.consume(n), Ok(n));
            buf[..n].to_vec()
        },
        outcome => panic!("expected bytes, got {outcome:?}"),
    }
}

/// Opens a pair whose slave is unlocked and open.
fn open_pair() -> (PtyEnd, PtyEnd) {
    let master: PtyEnd = open_master(AccessMode::ReadWrite).expect("open master");
    master.set_locked(false);
    let slave: PtyEnd = open_slave(master.index(), AccessMode::ReadWrite).expect("open slave");
    (master, slave)
}

/// Input written to the master is echoed back to it, and read whole from the slave once its line
/// is complete; output written to the slave is read from the master with newlines expanded.
#[test]
fn data_flows_both_ways() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();

    assert_eq!(master.write(b"hello"), Ok(PipeWriteOutcome::Wrote(5)));
    assert_eq!(read_now(&slave), Ok(PipeReadOutcome::WouldBlock), "the line is incomplete");
    assert_eq!(master.write(b"\n"), Ok(PipeWriteOutcome::Wrote(1)));
    assert_eq!(read_bytes(&slave), b"hello\n");
    assert_eq!(read_bytes(&master), b"hello\r\n", "the input is echoed");

    assert_eq!(slave.write(b"out\n"), Ok(PipeWriteOutcome::Wrote(4)));
    assert_eq!(read_bytes(&master), b"out\r\n");
    slave.with_discipline(|terminal| terminal.termios.c_oflag &= !ONLCR);
    assert_eq!(slave.write(b"raw\n"), Ok(PipeWriteOutcome::Wrote(4)));
    assert_eq!(read_bytes(&master), b"raw\n");
    assert_eq!(master.write(b"echo\n"), Ok(PipeWriteOutcome::Wrote(5)));
    assert_eq!(read_bytes(&slave), b"echo\n");
    assert_eq!(read_bytes(&master), b"echo\n", "the echo of a line follows ONLCR");
    assert_eq!(read_now(&master), Ok(PipeReadOutcome::WouldBlock));
}

/// A raw-mode slave reads input at once, without echo once `ECHO` is cleared and with echo that
/// follows `ONLCR` while it is set, and `VEOF` on an empty canonical line is read as one
/// end-of-file.
#[test]
fn line_discipline_modes() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();

    master.with_discipline(|terminal| terminal.termios.c_lflag &= !(ICANON | ECHO));
    assert_eq!(master.write(b"ab"), Ok(PipeWriteOutcome::Wrote(2)));
    assert_eq!(read_bytes(&slave), b"ab");
    master.with_discipline(|terminal| terminal.termios.c_cc[VMIN] = 0);
    assert_eq!(slave.poll(POLLIN), 0, "a read that returns no byte is not ready");
    assert_eq!(read_now(&master), Ok(PipeReadOutcome::WouldBlock), "nothing is echoed");
    master.with_discipline(|terminal| terminal.termios.c_lflag |= ECHO);
    assert_eq!(master.write(b"c\n"), Ok(PipeWriteOutcome::Wrote(2)));
    assert_eq!(read_bytes(&slave), b"c\n");
    assert_eq!(read_bytes(&master), b"c\r\n", "the echo of a raw newline follows ONLCR");

    slave.with_discipline(|terminal| terminal.termios.c_lflag |= ICANON);
    assert_eq!(master.write(b"\x04"), Ok(PipeWriteOutcome::Wrote(1)));
    let mut buf: [u8; 8] = [0; 8];
    assert_eq!(slave.peek(&mut buf), Ok(PipeReadOutcome::Eof));
    assert_eq!(slave.consume(0), Ok(0));
    assert_eq!(slave.peek(&mut buf), Ok(PipeReadOutcome::WouldBlock), "the EOF is consumed");
}

/// The signal characters flush the input of the slave but signal no process.
#[test]
fn signal_characters_signal_nobody() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();

    assert_eq!(master.write(b"lost\x03kept\n"), Ok(PipeWriteOutcome::Wrote(10)));
    assert_eq!(read_bytes(&slave), b"kept\n");
    assert_eq!(read_bytes(&master), b"^Ckept\r\n", "the flushed input is not echoed");
    assert!(slave
        .with_discipline(|terminal| terminal.take_signals())
        .is_empty());
}

/// The input and the output are bounded: a write that does not fit reports that it would block, a
/// slave polls writable only while a newline fits, and a full canonical line drops the bytes that
/// would make it longer.
#[test]
fn queues_are_bounded() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();
    let block: Vec<u8> = ::alloc::vec![b'x'; OUTPUT_CAPACITY];

    assert_eq!(slave.write(&block[1..]), Ok(PipeWriteOutcome::Wrote(OUTPUT_CAPACITY - 1)));
    assert_eq!(slave.poll(POLLOUT), 0, "a newline needs room for its carriage return");
    assert_eq!(slave.write(b"\n"), Ok(PipeWriteOutcome::WouldBlock));
    slave.with_discipline(|terminal| terminal.termios.c_oflag &= !ONLCR);
    assert_eq!(slave.poll(POLLOUT), POLLOUT);
    assert_eq!(slave.write(b"yy"), Ok(PipeWriteOutcome::Wrote(1)));
    assert_eq!(slave.poll(POLLOUT), 0);
    let mut buf: [u8; OUTPUT_CAPACITY] = [0; OUTPUT_CAPACITY];
    assert_eq!(master.peek(&mut buf), Ok(PipeReadOutcome::Read(OUTPUT_CAPACITY)));
    assert_eq!(master.consume(OUTPUT_CAPACITY), Ok(OUTPUT_CAPACITY));

    master.with_discipline(|terminal| terminal.termios.c_lflag &= !ECHO);
    let line: Vec<u8> = ::alloc::vec![b'z'; INPUT_CAPACITY + 8];
    assert_eq!(master.write(&line), Ok(PipeWriteOutcome::Wrote(line.len())));
    assert_eq!(master.write(b"\n"), Ok(PipeWriteOutcome::Wrote(1)));
    assert_eq!(master.write(b"more\n"), Ok(PipeWriteOutcome::WouldBlock), "the input is full");
    let mut input: [u8; INPUT_CAPACITY] = [0; INPUT_CAPACITY];
    assert_eq!(slave.peek(&mut input), Ok(PipeReadOutcome::Read(INPUT_CAPACITY)));
    assert_eq!(input[INPUT_CAPACITY - 1], b'\n', "the line keeps room for its terminator");
    assert_eq!(slave.consume(INPUT_CAPACITY), Ok(INPUT_CAPACITY));
    assert_eq!(master.write(b"more\n"), Ok(PipeWriteOutcome::Wrote(5)));
}

/// Closing the master hangs the slave up, and closing every slave fails the reads of the master
/// once its output is drained, while the input that the master writes waits for the next slave.
#[test]
fn closing_an_end_hangs_up_the_other() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();
    assert_eq!(slave.write(b"bye"), Ok(PipeWriteOutcome::Wrote(3)));
    drop(slave);
    assert_eq!(master.poll(POLLIN | POLLOUT), POLLIN | POLLOUT | POLLHUP);
    assert_eq!(read_bytes(&master), b"bye");
    assert_eq!(read_now(&master), Err(Fat32Error::IoError));
    assert_eq!(master.write(b"x\n"), Ok(PipeWriteOutcome::Wrote(2)), "no slave is open");
    assert_eq!(read_bytes(&master), b"x\r\n", "the input is echoed");
    assert_eq!(read_now(&master), Err(Fat32Error::IoError));

    let slave: PtyEnd = open_slave(master.index(), AccessMode::ReadWrite).expect("reopen slave");
    assert_eq!(read_now(&master), Ok(PipeReadOutcome::WouldBlock), "the slave is open again");
    assert_eq!(read_bytes(&slave), b"x\n", "the input waited for the slave");
    assert_eq!(master.write(b"left\n"), Ok(PipeWriteOutcome::Wrote(5)));
    let index: u32 = master.index();
    drop(master);
    assert!(!slave_exists(index), "the slave leaves /dev/pts with its master");
    assert_eq!(slave.poll(POLLIN | POLLOUT), POLLIN | POLLHUP);
    assert_eq!(read_bytes(&slave), b"left\n");
    assert_eq!(read_now(&slave), Ok(PipeReadOutcome::Eof));
    assert_eq!(slave.write(b"x"), Err(Fat32Error::IoError));
}

/// The slave of a new pair is locked, a pair keeps its index until both ends are closed, and the
/// lowest free index is reused.
#[test]
fn pairs_are_locked_and_reclaimed() {
    let _guard = FORK_TEST_GUARD.lock();
    let master: PtyEnd = open_master(AccessMode::ReadWrite).expect("open master");
    let index: u32 = master.index();
    assert!(slave_exists(index));
    assert!(slave_indices().contains(&index));
    assert_eq!(open_slave(index, AccessMode::ReadWrite).err(), Some(Fat32Error::IoError));
    master.set_locked(false);
    let slave: PtyEnd = open_slave(index, AccessMode::ReadOnly).expect("open slave");
    assert_eq!(slave.write(b"x"), Err(Fat32Error::InvalidFd), "the slave is read-only");

    drop(master);
    assert_eq!(open_slave(index, AccessMode::ReadWrite).err(), Some(Fat32Error::NotFound));
    let other: PtyEnd = open_master(AccessMode::ReadWrite).expect("open another master");
    assert_ne!(other.index(), index, "the index stays taken while the slave is open");
    drop(slave);
    let reused: PtyEnd = open_master(AccessMode::ReadWrite).expect("reuse the index");
    assert_eq!(reused.index(), index);
    drop(other);
    drop(reused);
}

/// The two channels of a pair are distinct, peers of each other, and apart from pipe identities.
#[test]
fn channels_pair_up() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();
    assert_eq!(master.read_channel(), slave.write_channel());
    assert_eq!(master.write_channel(), slave.read_channel());
    assert_ne!(master.read_channel(), master.write_channel());
    assert_eq!(peer_channel(master.read_channel()), Some(master.write_channel()));
    assert_eq!(peer_channel(master.write_channel()), Some(master.read_channel()));
    assert_eq!(peer_channel(1), None);
}

/// The events of an end follow its access mode.
#[test]
fn poll_follows_access() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();
    assert_eq!(master.write(b"x\n"), Ok(PipeWriteOutcome::Wrote(2)));
    let both: c_short = POLLIN | POLLOUT;
    assert_eq!(slave.poll(both), both);
    let reader: PtyEnd = open_slave(master.index(), AccessMode::ReadOnly).expect("open reader");
    assert_eq!(reader.poll(both), POLLIN);
    drop(reader);
    drop(slave);
    drop(master);
}

/// A pair has the terminal attributes of the console and an empty window size, its own, which the
/// master and the slave share.
#[test]
fn pairs_have_their_own_attributes() {
    let _guard = FORK_TEST_GUARD.lock();
    let (master, slave) = open_pair();
    let (other_master, other_slave) = open_pair();
    assert_eq!(slave.with_discipline(|terminal| terminal.termios), Termios::console_default());
    assert_eq!(slave.with_discipline(|terminal| terminal.winsize), Winsize::default());

    let resized: Winsize = Winsize {
        ws_row: 25,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    master.with_discipline(|terminal| terminal.winsize = resized);
    assert_eq!(slave.with_discipline(|terminal| terminal.winsize), resized);
    assert_eq!(other_slave.with_discipline(|terminal| terminal.winsize), Winsize::default());
    drop((master, slave, other_master, other_slave));
}
