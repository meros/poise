//! The Wayland wire format, and sockets that carry bytes with file descriptors.
//!
//! Everything read here comes from an app that may be broken or hostile: every length is checked and
//! every buffer has a limit.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use crate::table::ArgType;

/// libwayland and wayland-rs both stop at 28 descriptors in one `recvmsg`.
const MAX_FDS_PER_SEND: usize = 28;
/// Descriptors that may wait for the message that uses them. libwayland keeps at most 1024.
const MAX_WAITING_FDS: usize = 1024;
const READ_SIZE: usize = 64 * 1024;
const MAX_MESSAGE: usize = 0xffff;

/// How many descriptors one app makes the host keep open.
#[derive(Debug, Clone, Default)]
pub struct FdCount(Rc<Cell<usize>>);

impl FdCount {
    #[must_use]
    pub fn get(&self) -> usize {
        self.0.get()
    }
}

/// An open descriptor that counts for the app it came from.
#[derive(Debug)]
pub struct HeldFd {
    fd: OwnedFd,
    count: FdCount,
}

impl HeldFd {
    #[must_use]
    pub fn new(fd: OwnedFd, count: &FdCount) -> Rc<Self> {
        count.0.set(count.0.get() + 1);
        Rc::new(Self {
            fd,
            count: count.clone(),
        })
    }
}

impl Drop for HeldFd {
    fn drop(&mut self) {
        self.count.0.set(self.count.0.get().saturating_sub(1));
    }
}

impl AsFd for HeldFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for HeldFd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

#[derive(Debug, Clone)]
pub enum Arg {
    Word(u32),
    Str(Option<Vec<u8>>),
    Array(Vec<u8>),
    Fd(Rc<HeldFd>),
    /// An object id on the wire the message was read from (or is written to); 0 is none.
    Object(u32),
    NewId(u32),
}

impl Arg {
    #[must_use]
    pub fn word(&self) -> u32 {
        match self {
            Self::Word(w) | Self::Object(w) | Self::NewId(w) => *w,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The message ends inside an argument, or goes on after the last one.
    Length,
    MissingFd,
    /// A `None` where the protocol wants an object.
    NullObject,
    /// A string without its terminating zero.
    Str,
    /// The header has an impossible size.
    Header,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "message length does not match its arguments",
            Self::MissingFd => "file descriptor expected",
            Self::NullObject => "null value for a required object",
            Self::Str => "string without end",
            Self::Header => "bad message size",
        })
    }
}

fn take_word(body: &mut &[u8]) -> Result<u32, WireError> {
    let (word, rest) = body.split_first_chunk::<4>().ok_or(WireError::Length)?;
    *body = rest;
    Ok(u32::from_ne_bytes(*word))
}

fn take_bytes(body: &mut &[u8], len: u32) -> Result<Vec<u8>, WireError> {
    let len = usize::try_from(len).map_err(|_| WireError::Length)?;
    let padded = len.checked_next_multiple_of(4).ok_or(WireError::Length)?;
    if body.len() < padded {
        return Err(WireError::Length);
    }
    let bytes = body[..len].to_vec();
    *body = &body[padded..];
    Ok(bytes)
}

/// Decode the arguments of one message.
///
/// # Errors
/// The message does not have these arguments.
pub fn decode(
    mut body: &[u8],
    types: &[ArgType],
    fds: &mut VecDeque<Rc<HeldFd>>,
) -> Result<Vec<Arg>, WireError> {
    let mut args = Vec::with_capacity(types.len());
    for ty in types {
        args.push(match ty {
            ArgType::Word => Arg::Word(take_word(&mut body)?),
            ArgType::Str => match take_word(&mut body)? {
                0 => Arg::Str(None),
                len => {
                    let mut s = take_bytes(&mut body, len)?;
                    if s.pop() != Some(0) {
                        return Err(WireError::Str);
                    }
                    Arg::Str(Some(s))
                }
            },
            ArgType::Array => {
                let len = take_word(&mut body)?;
                Arg::Array(take_bytes(&mut body, len)?)
            }
            ArgType::Fd => Arg::Fd(fds.pop_front().ok_or(WireError::MissingFd)?),
            ArgType::Object | ArgType::NewId => {
                let id = take_word(&mut body)?;
                if id == 0 {
                    return Err(WireError::NullObject);
                }
                if *ty == ArgType::NewId {
                    Arg::NewId(id)
                } else {
                    Arg::Object(id)
                }
            }
            ArgType::NullableObject => Arg::Object(take_word(&mut body)?),
        });
    }
    if body.is_empty() {
        Ok(args)
    } else {
        Err(WireError::Length)
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8], terminator: &[u8]) {
    let len = bytes.len() + terminator.len();
    out.extend_from_slice(&(len as u32).to_ne_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(terminator);
    out.resize(out.len() + len.next_multiple_of(4) - len, 0);
}

/// Whether a socket can still be used after an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Open,
    Closed,
}

#[derive(Debug, Default)]
struct Chunk {
    bytes: Vec<u8>,
    sent: usize,
    fds: Vec<Rc<HeldFd>>,
}

/// One end of a socket with its read and write buffers. Never blocks.
#[derive(Debug)]
pub struct Conn {
    sock: UnixStream,
    input: Vec<u8>,
    read_to: usize,
    pub fds: VecDeque<Rc<HeldFd>>,
    count: FdCount,
    output: VecDeque<Chunk>,
    queued: usize,
}

impl Conn {
    /// # Errors
    /// The socket cannot be made non-blocking.
    pub fn new(sock: UnixStream, count: FdCount) -> io::Result<Self> {
        sock.set_nonblocking(true)?;
        Ok(Self {
            sock,
            input: Vec::new(),
            read_to: 0,
            fds: VecDeque::new(),
            count,
            output: VecDeque::new(),
            queued: 0,
        })
    }

    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    /// Bytes that wait until the other side reads.
    #[must_use]
    pub const fn queued(&self) -> usize {
        self.queued
    }

    /// Read what is there, up to one buffer. `Closed` also when the other side floods descriptors.
    pub fn read(&mut self) -> Link {
        if self.read_to > 0 {
            self.input.drain(..self.read_to);
            self.read_to = 0;
        }
        let old = self.input.len();
        self.input.resize(old + READ_SIZE, 0);
        let mut fds = Vec::new();
        let got = recv_with_fds(&self.sock, &mut self.input[old..], &mut fds);
        self.input
            .truncate(old + got.as_ref().map_or(0, |(n, _)| *n));
        self.fds
            .extend(fds.into_iter().map(|fd| HeldFd::new(fd, &self.count)));
        match got {
            Ok((0, _)) => Link::Closed,
            // Lost descriptors: later messages would get the wrong ones.
            Ok((_, true)) => Link::Closed,
            Ok(_) if self.fds.len() > MAX_WAITING_FDS => Link::Closed,
            Ok(_) => Link::Open,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Link::Open,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Link::Open,
            Err(_) => Link::Closed,
        }
    }

    /// The next complete Wayland message: object, opcode, body.
    ///
    /// # Errors
    /// [`WireError::Header`] for a size that no message can have.
    pub fn next_message(&mut self) -> Result<Option<(u32, u16, Vec<u8>)>, WireError> {
        let data = &self.input[self.read_to..];
        let Some(([a, b], _)) = data
            .split_first_chunk::<8>()
            .map(|(h, rest)| (split_header(h), rest))
        else {
            return Ok(None);
        };
        let (size, op) = ((b >> 16) as usize, b as u16);
        if size < 8 || size % 4 != 0 {
            return Err(WireError::Header);
        }
        if data.len() < size {
            return Ok(None);
        }
        let body = data[8..size].to_vec();
        self.read_to += size;
        Ok(Some((a, op, body)))
    }

    /// The next complete control frame (a length and that many bytes).
    ///
    /// # Errors
    /// [`WireError::Header`] for a frame larger than `limit`.
    pub fn next_frame(&mut self, limit: usize) -> Result<Option<Vec<u8>>, WireError> {
        let data = &self.input[self.read_to..];
        let Some((len, rest)) = data.split_first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_ne_bytes(*len) as usize;
        if len > limit {
            return Err(WireError::Header);
        }
        if rest.len() < len {
            return Ok(None);
        }
        let frame = rest[..len].to_vec();
        self.read_to += 4 + len;
        Ok(Some(frame))
    }

    /// Bytes that were read and not taken yet.
    #[must_use]
    pub fn unread(&self) -> &[u8] {
        &self.input[self.read_to..]
    }

    /// Take the next `len` bytes, when they are there.
    pub fn take(&mut self, len: usize) -> Option<Vec<u8>> {
        let bytes = self.unread().get(..len)?.to_vec();
        self.read_to += len;
        Some(bytes)
    }

    /// Queue bytes as they are.
    pub fn send_raw(&mut self, bytes: &[u8]) {
        self.queue(bytes, Vec::new());
    }

    /// Queue one Wayland message. Returns `false` (and queues nothing) when it is too long.
    #[must_use]
    pub fn send(&mut self, object: u32, op: u16, args: &[Arg]) -> bool {
        let mut body = Vec::with_capacity(8 + args.len() * 4);
        body.extend_from_slice(&[0; 8]);
        let mut fds = Vec::new();
        for arg in args {
            match arg {
                Arg::Word(w) | Arg::Object(w) | Arg::NewId(w) => {
                    body.extend_from_slice(&w.to_ne_bytes());
                }
                Arg::Str(None) => body.extend_from_slice(&[0; 4]),
                Arg::Str(Some(s)) => put_bytes(&mut body, s, &[0]),
                Arg::Array(a) => put_bytes(&mut body, a, &[]),
                Arg::Fd(fd) => fds.push(fd.clone()),
            }
        }
        if body.len() > MAX_MESSAGE {
            return false;
        }
        body[..4].copy_from_slice(&object.to_ne_bytes());
        let size = (body.len() as u32) << 16 | u32::from(op);
        body[4..8].copy_from_slice(&size.to_ne_bytes());
        self.queue(&body, fds);
        true
    }

    /// Queue one control frame.
    pub fn send_frame(&mut self, frame: &[u8], fds: Vec<Rc<HeldFd>>) {
        let mut bytes = (frame.len() as u32).to_ne_bytes().to_vec();
        bytes.extend_from_slice(frame);
        self.queue(&bytes, fds);
    }

    fn queue(&mut self, bytes: &[u8], fds: Vec<Rc<HeldFd>>) {
        self.queued += bytes.len();
        // A chunk that is partly sent has also sent its descriptors.
        match self.output.back_mut() {
            Some(c)
                if c.sent == 0
                    && c.fds.len() + fds.len() <= MAX_FDS_PER_SEND
                    && c.bytes.len() < READ_SIZE =>
            {
                c.bytes.extend_from_slice(bytes);
                c.fds.extend(fds);
            }
            _ => self.output.push_back(Chunk {
                bytes: bytes.to_vec(),
                sent: 0,
                fds,
            }),
        }
    }

    /// Write what the socket takes.
    pub fn flush(&mut self) -> Link {
        while let Some(chunk) = self.output.front_mut() {
            let fds = if chunk.sent == 0 { &chunk.fds[..] } else { &[] };
            match send_with_fds(&self.sock, &chunk.bytes[chunk.sent..], fds) {
                Ok(n) => {
                    chunk.sent += n;
                    self.queued -= n;
                    chunk.fds.clear();
                    if chunk.sent == chunk.bytes.len() {
                        self.output.pop_front();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Link::Closed,
            }
        }
        Link::Open
    }

    /// Whether the other end is gone (without reading).
    #[must_use]
    pub fn hung_up(&self) -> bool {
        self.poll_now(0) & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
    }

    /// Whether a read gets something now: bytes, or that the other end is gone.
    #[must_use]
    pub fn readable(&self) -> bool {
        self.poll_now(libc::POLLIN) != 0
    }

    fn poll_now(&self, events: i16) -> i16 {
        let mut p = libc::pollfd {
            fd: self.raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one valid pollfd, no waiting.
        let n = unsafe { libc::poll(&raw mut p, 1, 0) };
        if n > 0 { p.revents } else { 0 }
    }
}

fn split_header(h: &[u8; 8]) -> [u32; 2] {
    let word = |i: usize| u32::from_ne_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    [word(0), word(4)]
}

/// Space for the control data of [`MAX_FDS_PER_SEND`] or, when reading, of the kernel's limit of 253.
#[repr(C, align(8))]
struct CmsgBuffer([u8; 1088]);

/// Returns the number of bytes, and whether descriptors were lost.
fn recv_with_fds(
    sock: &UnixStream,
    buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
) -> io::Result<(usize, bool)> {
    let mut space = CmsgBuffer([0; 1088]);
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: an all-zero msghdr is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = space.0.as_mut_ptr().cast();
    msg.msg_controllen = space.0.len() as _;
    // SAFETY: `msg` points at live buffers with the right lengths.
    let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &raw mut msg, libc::MSG_CMSG_CLOEXEC) };
    let n = usize::try_from(n).map_err(|_| io::Error::last_os_error())?;
    // SAFETY: the kernel filled in `msg`, and the CMSG macros stay inside `space`.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                let len = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for i in 0..len / size_of::<RawFd>() {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
        }
    }
    Ok((n, msg.msg_flags & libc::MSG_CTRUNC != 0))
}

fn send_with_fds(sock: &UnixStream, bytes: &[u8], fds: &[Rc<HeldFd>]) -> io::Result<usize> {
    debug_assert!(fds.len() <= MAX_FDS_PER_SEND);
    let mut space = CmsgBuffer([0; 1088]);
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: an all-zero msghdr is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        let len = (fds.len().min(MAX_FDS_PER_SEND) * size_of::<RawFd>()) as u32;
        msg.msg_control = space.0.as_mut_ptr().cast();
        // SAFETY: `space` holds MAX_FDS_PER_SEND descriptors with their header.
        unsafe {
            msg.msg_controllen = libc::CMSG_SPACE(len) as _;
            let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(len) as _;
            let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
            for (i, fd) in fds.iter().take(MAX_FDS_PER_SEND).enumerate() {
                data.add(i).write_unaligned(fd.as_raw_fd());
            }
        }
    }
    // SAFETY: `msg` points at live buffers with the right lengths.
    let n = unsafe {
        libc::sendmsg(
            sock.as_raw_fd(),
            &raw const msg,
            libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
        )
    };
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}
