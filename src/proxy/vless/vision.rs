//! The `xtls-rprx-vision` flow.
//!
//! With this flow the two ends of a VLESS connection do two things to the
//! stream that travels inside the outer TLS connection:
//!
//! 1. **The first packets are padded.** A connection that carries TLS inside
//!    TLS gives itself away by the sizes of its first packets - they are the
//!    sizes of a TLS handshake. Each of those packets is therefore sent as a
//!    *block*: a header, the content, and padding of random length.
//!
//!    ```text
//!    [user id (16), first block of a direction only]
//!    command (1) | content length (2) | padding length (2) | content | padding
//!    ```
//!
//!    The command says what follows the block: another block
//!    ([`CONTINUE`]), the stream as it is ([`END`]), or the stream as it is
//!    *outside the outer connection* ([`DIRECT`]).
//!
//! 2. **Inner TLS 1.3 is not encrypted twice.** Once the connection inside
//!    turns out to be TLS 1.3, its records are already encrypted and look
//!    like nothing in particular. The sender then says [`DIRECT`] and from
//!    the next write on puts the records straight onto the socket, without
//!    the outer TLS layer; the receiver reads them from the socket the same
//!    way.
//!
//! Both ends watch the first packets of both directions to find out what the
//! inner connection is ([`Traffic`]). Each direction switches on its own:
//! the sender of a direction decides, the receiver follows the command.
//!
//! This module is the bookkeeping only - which bytes to send and where they
//! go; it does not touch sockets. The wire behaviour follows the reference
//! implementation (Xray-core), with which it has to interoperate.

/// The most bytes one block takes, header included.
pub const BLOCK_SIZE: usize = 8192;
/// The user id and the header that precede the content of a block.
const BLOCK_OVERHEAD: usize = 16 + 5;
/// A piece of a write that is at least this long is split before padding,
/// so that it fits a block.
const SPLIT_FROM: usize = BLOCK_SIZE - BLOCK_OVERHEAD;

/// Another block follows.
pub const CONTINUE: u8 = 0;
/// The padding ends: what follows this block is the stream as it is.
pub const END: u8 = 1;
/// As [`END`], and what follows travels outside the outer connection.
pub const DIRECT: u8 = 2;

const TLS_HANDSHAKE: u8 = 0x16;
const TLS_APPLICATION_DATA: [u8; 3] = [0x17, 0x03, 0x03];
const SERVER_HELLO_START: [u8; 3] = [TLS_HANDSHAKE, 0x03, 0x03];
const CLIENT_HELLO: u8 = 0x01;
const SERVER_HELLO: u8 = 0x02;
/// The `supported_versions` extension of a server hello choosing TLS 1.3.
const TLS13_CHOSEN: [u8; 6] = [0x00, 0x2b, 0x00, 0x02, 0x03, 0x04];

/// How many packets, over both directions, are looked at to find out what
/// the inner connection is.
const PACKETS_TO_LOOK_AT: i32 = 8;

/// What both ends learn about the inner connection from its first packets.
/// One per connection, shared by the two directions.
#[derive(Debug, Clone)]
pub struct Traffic {
    id: [u8; 16],
    /// Packets still to be looked at.
    to_look_at: i32,
    /// The inner connection began like TLS.
    is_tls: bool,
    /// A server hello was seen (TLS 1.2 or later).
    is_tls12_or_above: bool,
    /// The inner connection is TLS 1.3 with a cipher suite whose records may
    /// be passed as they are.
    direct_allowed: bool,
    cipher: u16,
    /// Bytes of the server hello record not seen yet; -1 before the hello.
    remaining_server_hello: i32,
    /// Bytes of the server hello seen so far, across however many packets
    /// it took to arrive: a server that fragments it must not hide the
    /// cipher suite or the TLS 1.3 marker in the boundary between two of
    /// them.
    hello: Vec<u8>,
    /// The first bytes of a packet, held while there are too few of them
    /// yet to tell a server hello from a client hello from neither.
    header: Vec<u8>,
}

impl Drop for Traffic {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.id);
    }
}

impl Traffic {
    pub fn new(id: [u8; 16]) -> Traffic {
        Traffic {
            id,
            to_look_at: PACKETS_TO_LOOK_AT,
            is_tls: false,
            is_tls12_or_above: false,
            direct_allowed: false,
            cipher: 0,
            remaining_server_hello: -1,
            hello: Vec::new(),
            header: Vec::new(),
        }
    }

    /// Is the inner connection TLS 1.3 whose records may bypass the outer
    /// connection?
    pub fn direct_allowed(&self) -> bool {
        self.direct_allowed
    }

    /// Looks at one packet of either direction.
    fn look_at(&mut self, packet: &[u8]) {
        if self.to_look_at <= 0 {
            return;
        }
        self.to_look_at -= 1;
        let mut packet = packet;
        if self.remaining_server_hello < 0 {
            // Not yet known whether this is the start of a server hello: a
            // server that fragments it can hand over fewer than the 6
            // bytes needed to tell, in a packet of its own.
            if self.header.len() < 6 {
                let take = (6 - self.header.len()).min(packet.len());
                self.header.extend_from_slice(&packet[..take]);
                packet = &packet[take..];
                if self.header.len() < 6 {
                    return;
                }
            }
            if self.header[..3] == SERVER_HELLO_START && self.header[5] == SERVER_HELLO {
                self.remaining_server_hello =
                    (i32::from(self.header[3]) << 8 | i32::from(self.header[4])) + 5
                        - self.header.len() as i32;
                self.is_tls12_or_above = true;
                self.is_tls = true;
                self.hello = std::mem::take(&mut self.header);
            } else {
                if self.header[0] == TLS_HANDSHAKE
                    && self.header[1] == 0x03
                    && self.header[5] == CLIENT_HELLO
                {
                    self.is_tls = true;
                }
                self.header = Vec::new();
                return;
            }
        }
        if self.remaining_server_hello > 0 {
            // A server that fragments the hello can split it anywhere: the
            // cipher suite and the TLS 1.3 marker are looked for in what
            // has been seen of it so far, not only in this one packet.
            let take = (self.remaining_server_hello as usize).min(packet.len());
            self.remaining_server_hello = self.remaining_server_hello.saturating_sub(take as i32);
            self.hello.extend_from_slice(&packet[..take]);
            if self.cipher == 0 {
                // Record header (5), handshake header (4), version (2),
                // random (32), then the session id and the cipher suite.
                if let Some(&session_id) = self.hello.get(43) {
                    let at = 43 + usize::from(session_id) + 1;
                    if let Some(suite) = self.hello.get(at..at + 2) {
                        self.cipher = u16::from(suite[0]) << 8 | u16::from(suite[1]);
                    }
                }
            }
            if contains(&self.hello, &TLS13_CHOSEN) {
                // TLS 1.3. Records protected with an eight-byte tag are the
                // one kind that is not passed as it is.
                if matches!(self.cipher, 0x1301..=0x1304) {
                    self.direct_allowed = true;
                }
                self.to_look_at = 0;
                self.hello = Vec::new();
            } else if self.remaining_server_hello <= 0 {
                // The whole hello without that extension: TLS 1.2.
                self.to_look_at = 0;
                self.hello = Vec::new();
            }
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Removes the padding of one direction (for a client: of what the server
/// sends).
#[derive(Debug, Clone)]
pub struct Unpadder {
    /// Header bytes of the current block still to come; -1 while no block
    /// has begun.
    remaining_command: i32,
    remaining_content: i32,
    remaining_padding: i32,
    command: u8,
    /// More blocks are expected.
    within_padding: bool,
    /// The peer said [`DIRECT`].
    direct: bool,
    /// Bytes held while no block has begun and too few of them have
    /// arrived yet to tell whether they start with the user id.
    pending: Vec<u8>,
}

impl Default for Unpadder {
    fn default() -> Self {
        Unpadder::new()
    }
}

impl Unpadder {
    pub fn new() -> Unpadder {
        Unpadder {
            remaining_command: -1,
            remaining_content: -1,
            remaining_padding: -1,
            command: CONTINUE,
            within_padding: true,
            direct: false,
            pending: Vec::new(),
        }
    }

    /// Has the peer said that its bytes now arrive outside the outer
    /// connection?
    pub fn is_direct(&self) -> bool {
        self.direct
    }

    /// Takes one piece of data received through the outer connection and
    /// appends the content it carries to `out`.
    ///
    /// Returns `true` when the peer has switched to sending outside the
    /// outer connection: everything after this piece - including bytes that
    /// were already read from the socket - is content as it is.
    pub fn read(&mut self, traffic: &mut Traffic, piece: &[u8], out: &mut Vec<u8>) -> bool {
        if self.direct {
            out.extend_from_slice(piece);
            return true;
        }
        let start = out.len();
        if self.within_padding || traffic.to_look_at > 0 {
            self.unpad(&traffic.id, piece, out);
            let mid_block = (1..5).contains(&self.remaining_command)
                || self.remaining_content > 0
                || self.remaining_padding > 0;
            if mid_block || self.command == CONTINUE {
                self.within_padding = true;
            } else if self.command == END {
                self.within_padding = false;
            } else if self.command == DIRECT {
                self.within_padding = false;
                self.direct = true;
            }
        } else {
            out.extend_from_slice(piece);
        }
        if out.len() > start {
            traffic.look_at(&out[start..]);
        }
        self.direct
    }

    fn unpad(&mut self, id: &[u8; 16], piece: &[u8], out: &mut Vec<u8>) {
        let mut piece = piece;
        let owned;
        if self.remaining_command == -1
            && self.remaining_content == -1
            && self.remaining_padding == -1
        {
            // No block has begun: padded data begins with the user id. A
            // server that splits its very first record can hand this
            // prefix over more than one call, so bytes too few to judge
            // yet are held rather than misread as already-unwrapped
            // content - which would desync framing for the rest of the
            // connection. Anything that still does not match once enough
            // has arrived is passed on as it is.
            if !self.pending.is_empty() || piece.len() < BLOCK_OVERHEAD {
                self.pending.extend_from_slice(piece);
                if self.pending.len() < BLOCK_OVERHEAD {
                    return;
                }
                owned = std::mem::take(&mut self.pending);
                piece = &owned;
            }
            if piece.len() >= BLOCK_OVERHEAD && piece[..16] == id[..] {
                piece = &piece[16..];
                self.remaining_command = 5;
            } else {
                out.extend_from_slice(piece);
                return;
            }
        }
        while !piece.is_empty() {
            if self.remaining_command > 0 {
                let byte = piece[0];
                piece = &piece[1..];
                match self.remaining_command {
                    5 => self.command = byte,
                    4 => self.remaining_content = i32::from(byte) << 8,
                    3 => self.remaining_content |= i32::from(byte),
                    2 => self.remaining_padding = i32::from(byte) << 8,
                    _ => self.remaining_padding |= i32::from(byte),
                }
                self.remaining_command -= 1;
            } else if self.remaining_content > 0 {
                let take = (self.remaining_content as usize).min(piece.len());
                out.extend_from_slice(&piece[..take]);
                piece = &piece[take..];
                self.remaining_content -= take as i32;
            } else {
                let skip = (self.remaining_padding.max(0) as usize).min(piece.len());
                piece = &piece[skip..];
                self.remaining_padding -= skip as i32;
            }
            if self.remaining_command <= 0
                && self.remaining_content <= 0
                && self.remaining_padding <= 0
            {
                // The block is complete.
                if self.command == CONTINUE {
                    self.remaining_command = 5;
                } else {
                    self.remaining_command = -1;
                    self.remaining_content = -1;
                    self.remaining_padding = -1;
                    // What follows the last block is not padded.
                    out.extend_from_slice(piece);
                    break;
                }
            }
        }
    }
}

/// Where the bytes of one write go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Through the outer connection (TLS or REALITY).
    Outer,
    /// Straight onto the socket.
    Socket,
}

/// Pads one direction (for a client: what the browser sends).
#[derive(Debug, Clone)]
pub struct Padder {
    /// The user id, until it has been written before the first block.
    id: Option<[u8; 16]>,
    padding: bool,
    /// The write after this one goes straight onto the socket.
    direct_next: bool,
    direct: bool,
}

impl Drop for Padder {
    fn drop(&mut self) {
        if let Some(ref mut id) = self.id {
            zeroize::Zeroize::zeroize(id);
        }
    }
}

impl Padder {
    pub fn new(id: [u8; 16]) -> Padder {
        Padder {
            id: Some(id),
            padding: true,
            direct_next: false,
            direct: false,
        }
    }

    /// Is this direction past its padding, sending straight onto the socket?
    pub fn is_direct(&self) -> bool {
        self.direct
    }

    /// Frames one write: appends to `out` the bytes to send for `data` and
    /// returns where they go.
    ///
    /// `data` is what the application sent in one piece. `None` stands for
    /// "nothing to send yet": a block of padding alone, which keeps the
    /// request header from travelling in a packet of its own, telling size.
    ///
    /// `random(n)` returns a number below `n`.
    pub fn write(
        &mut self,
        traffic: &mut Traffic,
        data: Option<&[u8]>,
        random: &mut dyn FnMut(u32) -> u32,
        out: &mut Vec<u8>,
    ) -> Via {
        if self.direct_next {
            self.direct_next = false;
            self.direct = true;
        }
        let via = if self.direct { Via::Socket } else { Via::Outer };
        let Some(data) = data else {
            if self.padding {
                self.block(&[], CONTINUE, true, random, out);
            }
            return via;
        };
        if traffic.to_look_at > 0 {
            for packet in data.chunks(BLOCK_SIZE) {
                traffic.look_at(packet);
            }
        }
        if !self.padding {
            out.extend_from_slice(data);
            return via;
        }
        let packets: Vec<&[u8]> = data.chunks(BLOCK_SIZE).collect();
        let complete = is_complete_records(data);
        let packets = reshape(packets);
        let last = packets.len().saturating_sub(1);
        let mut long = traffic.is_tls;
        for (index, packet) in packets.iter().enumerate() {
            let records = traffic.is_tls
                && packet.len() >= 6
                && packet[..3] == TLS_APPLICATION_DATA
                && complete;
            if records {
                // The handshake inside is over: application data follows.
                if traffic.direct_allowed {
                    self.direct_next = true;
                }
                let command = match (index == last, traffic.direct_allowed) {
                    (false, _) => CONTINUE,
                    (true, true) => DIRECT,
                    (true, false) => END,
                };
                self.block(packet, command, true, random, out);
                self.padding = false;
                long = false;
                continue;
            }
            if !traffic.is_tls12_or_above && traffic.to_look_at <= 1 {
                // Not TLS inside, as far as the first packets tell: the
                // padding ends here and the rest of this write follows it
                // as it is.
                self.padding = false;
                self.block(packet, END, long, random, out);
                for rest in &packets[index + 1..] {
                    out.extend_from_slice(rest);
                }
                break;
            }
            let command = if index == last && !self.padding {
                if traffic.direct_allowed {
                    DIRECT
                } else {
                    END
                }
            } else {
                CONTINUE
            };
            self.block(packet, command, long, random, out);
        }
        via
    }

    /// Appends one block. A short packet gets long padding while the sizes
    /// of the packets still tell something; later the padding is short.
    fn block(
        &mut self,
        content: &[u8],
        command: u8,
        long: bool,
        random: &mut dyn FnMut(u32) -> u32,
        out: &mut Vec<u8>,
    ) {
        let length = content.len();
        debug_assert!(length <= SPLIT_FROM);
        let wanted = if length < 900 && long {
            random(500) as usize + 900 - length
        } else {
            random(256) as usize
        };
        let padding = wanted.min(SPLIT_FROM.saturating_sub(length));
        if let Some(id) = self.id.take() {
            out.extend_from_slice(&id);
        }
        out.push(command);
        out.extend_from_slice(&(length as u16).to_be_bytes());
        out.extend_from_slice(&(padding as u16).to_be_bytes());
        out.extend_from_slice(content);
        out.resize(out.len() + padding, 0);
    }
}

/// Does `data` consist of whole TLS application data records and nothing
/// else?
fn is_complete_records(data: &[u8]) -> bool {
    let mut rest = data;
    while !rest.is_empty() {
        if rest.len() < 5 || rest[..3] != TLS_APPLICATION_DATA {
            return false;
        }
        let length = usize::from(rest[3]) << 8 | usize::from(rest[4]);
        if length == 0 || rest.len() < 5 + length {
            return false;
        }
        rest = &rest[5 + length..];
    }
    true
}

/// Splits packets that would not fit a block - before a TLS record that
/// begins inside the packet where there is one, in the middle otherwise.
fn reshape(packets: Vec<&[u8]>) -> Vec<&[u8]> {
    if packets.iter().all(|packet| packet.len() < SPLIT_FROM) {
        return packets;
    }
    let mut out = Vec::with_capacity(packets.len() + 2);
    for packet in packets {
        if packet.len() < SPLIT_FROM {
            out.push(packet);
            continue;
        }
        let at = packet
            .windows(3)
            .rposition(|window| window == TLS_APPLICATION_DATA)
            .filter(|at| (BLOCK_OVERHEAD..=SPLIT_FROM).contains(at))
            .unwrap_or(BLOCK_SIZE / 2);
        let (first, second) = packet.split_at(at);
        out.push(first);
        out.push(second);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 16] = *b"0123456789abcdef";

    /// A source of "random" numbers that always answers `value % n`.
    fn fixed(value: u32) -> impl FnMut(u32) -> u32 {
        move |n| value % n
    }

    /// A TLS 1.3 server hello record as a server sends it: `suite`, an empty
    /// or 32-byte session id, the supported_versions and key_share
    /// extensions.
    fn server_hello(suite: u16, tls13: bool) -> Vec<u8> {
        let mut body = vec![0x03, 0x03];
        body.extend_from_slice(&[0xab; 32]); // random
        body.push(32);
        body.extend_from_slice(&[0xcd; 32]); // session id
        body.extend_from_slice(&suite.to_be_bytes());
        body.push(0); // compression
        let mut extensions = Vec::new();
        if tls13 {
            extensions.extend_from_slice(&TLS13_CHOSEN);
        }
        extensions.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
        extensions.extend_from_slice(&[0xee; 32]);
        body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
        body.extend_from_slice(&extensions);
        let mut handshake = vec![SERVER_HELLO, 0, 0, body.len() as u8];
        handshake.extend_from_slice(&body);
        let mut record = vec![TLS_HANDSHAKE, 0x03, 0x03];
        record.extend_from_slice(&(handshake.len() as u16).to_be_bytes());
        record.extend_from_slice(&handshake);
        record
    }

    fn client_hello() -> Vec<u8> {
        let mut record = vec![TLS_HANDSHAKE, 0x03, 0x01, 0x02, 0x00, CLIENT_HELLO];
        record.resize(5 + 512, 0x11);
        record
    }

    fn application_data(length: usize) -> Vec<u8> {
        let mut record = TLS_APPLICATION_DATA.to_vec();
        record.extend_from_slice(&(length as u16).to_be_bytes());
        record.resize(5 + length, 0x77);
        record
    }

    /// Splits framed bytes back into (command, content) blocks.
    fn blocks(mut bytes: &[u8], with_id: bool) -> Vec<(u8, Vec<u8>, usize)> {
        if with_id {
            assert_eq!(&bytes[..16], &ID);
            bytes = &bytes[16..];
        }
        let mut found = Vec::new();
        while !bytes.is_empty() {
            let command = bytes[0];
            let content = usize::from(bytes[1]) << 8 | usize::from(bytes[2]);
            let padding = usize::from(bytes[3]) << 8 | usize::from(bytes[4]);
            found.push((command, bytes[5..5 + content].to_vec(), padding));
            bytes = &bytes[5 + content + padding..];
            if command != CONTINUE {
                break;
            }
        }
        assert!(
            bytes.is_empty(),
            "{} bytes after the last block",
            bytes.len()
        );
        found
    }

    #[test]
    fn the_first_packets_of_a_tls13_connection_are_padded_and_then_sent_directly() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut down = Unpadder::new();
        let mut random = fixed(100);

        // The browser's client hello: padded to at least 900 bytes.
        let hello = client_hello();
        let mut sent = Vec::new();
        assert_eq!(
            up.write(&mut traffic, Some(&hello), &mut random, &mut sent),
            Via::Outer
        );
        let framed = blocks(&sent, true);
        assert_eq!(framed.len(), 1);
        assert_eq!(framed[0].0, CONTINUE);
        assert_eq!(framed[0].1, hello);
        assert_eq!(framed[0].2, 100 + 900 - hello.len());
        assert!(traffic.is_tls);
        assert!(!traffic.direct_allowed());

        // The server's answer, padded by the server: its hello and the rest
        // of its flight.
        let mut server = Padder::new(ID);
        let mut server_traffic = Traffic::new(ID);
        server_traffic.look_at(&hello);
        let mut flight = server_hello(0x1301, true);
        flight.extend_from_slice(&[0x14, 0x03, 0x03, 0x00, 0x01, 0x01]);
        flight.extend_from_slice(&application_data(1200));
        let mut received = Vec::new();
        server.write(
            &mut server_traffic,
            Some(&flight),
            &mut random,
            &mut received,
        );
        let mut content = Vec::new();
        assert!(!down.read(&mut traffic, &received, &mut content));
        assert_eq!(content, flight);
        assert!(traffic.direct_allowed(), "TLS 1.3 with a known suite");

        // The browser's Finished comes with a change-cipher-spec in front:
        // not application data alone, so the padding goes on.
        let mut finished = vec![0x14, 0x03, 0x03, 0x00, 0x01, 0x01];
        finished.extend_from_slice(&application_data(53));
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&finished), &mut random, &mut sent),
            Via::Outer
        );
        let framed = blocks(&sent, false);
        assert_eq!(
            framed,
            vec![(CONTINUE, finished.clone(), 100 + 900 - finished.len())]
        );

        // The first request: application data records and nothing else. The
        // block says DIRECT and still travels through the outer connection.
        let request = application_data(300);
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&request), &mut random, &mut sent),
            Via::Outer
        );
        assert_eq!(
            blocks(&sent, false),
            vec![(DIRECT, request.clone(), 100 + 900 - request.len())]
        );
        assert!(!up.is_direct());

        // Everything after it goes onto the socket as it is.
        let more = application_data(4000);
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&more), &mut random, &mut sent),
            Via::Socket
        );
        assert_eq!(sent, more);
        assert!(up.is_direct());

        // The server does the same in its direction; the client follows.
        let page = application_data(700);
        received.clear();
        server.write(&mut server_traffic, Some(&page), &mut random, &mut received);
        content.clear();
        assert!(down.read(&mut traffic, &received, &mut content));
        assert_eq!(content, page);
        assert!(down.is_direct());
    }

    #[test]
    fn tls12_inside_ends_the_padding_without_leaving_the_outer_connection() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut random = fixed(7);
        let mut sent = Vec::new();
        up.write(&mut traffic, Some(&client_hello()), &mut random, &mut sent);
        // A server hello without the TLS 1.3 extension.
        traffic.look_at(&server_hello(0xc02f, false));
        assert!(traffic.is_tls12_or_above);
        assert!(!traffic.direct_allowed());
        assert_eq!(traffic.to_look_at, 0);

        let request = application_data(200);
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&request), &mut random, &mut sent),
            Via::Outer
        );
        assert_eq!(
            blocks(&sent, false),
            vec![(END, request.clone(), 7 + 900 - request.len())]
        );
        // From now on the data is neither padded nor redirected.
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&request), &mut random, &mut sent),
            Via::Outer
        );
        assert_eq!(sent, request);
        assert!(!up.is_direct());
    }

    #[test]
    fn a_suite_with_a_short_tag_is_not_sent_directly() {
        let mut traffic = Traffic::new(ID);
        traffic.look_at(&server_hello(0x1305, true));
        assert!(traffic.is_tls12_or_above);
        assert!(!traffic.direct_allowed());
        let mut traffic = Traffic::new(ID);
        traffic.look_at(&server_hello(0x1303, true));
        assert!(traffic.direct_allowed());
        // A session id length that points past the packet is not followed.
        let mut hello = server_hello(0x1301, true);
        hello[43] = 0xff;
        let mut traffic = Traffic::new(ID);
        traffic.look_at(&hello);
        assert!(!traffic.direct_allowed());
    }

    #[test]
    fn a_server_hello_split_anywhere_across_two_packets_is_still_read_whole() {
        // The cipher suite and the TLS 1.3 marker must be found whichever
        // of the two packets each one's bytes end up split across - not
        // only when the whole hello arrives in one piece.
        let record = server_hello(0x1301, true);
        for split in 0..=record.len() {
            let mut traffic = Traffic::new(ID);
            traffic.look_at(&record[..split]);
            traffic.look_at(&record[split..]);
            assert!(traffic.direct_allowed(), "split at {split}");
            assert!(traffic.is_tls12_or_above, "split at {split}");
        }
    }

    #[test]
    fn data_that_is_not_tls_stops_being_padded_after_the_first_packets() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut random = fixed(3);
        let request = b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n".to_vec();
        let mut commands = Vec::new();
        for round in 0..8 {
            let mut sent = Vec::new();
            assert_eq!(
                up.write(&mut traffic, Some(&request), &mut random, &mut sent),
                Via::Outer
            );
            if up.padding || commands.last() != Some(&END) {
                let framed = blocks(&sent, round == 0);
                assert_eq!(framed[0].1, request);
                // Not TLS: the padding is short.
                assert_eq!(framed[0].2, 3);
                commands.push(framed[0].0);
            } else {
                assert_eq!(sent, request, "round {round}");
            }
        }
        // Seven packets are padded; the last of them ends the padding.
        assert_eq!(
            commands,
            vec![CONTINUE, CONTINUE, CONTINUE, CONTINUE, CONTINUE, CONTINUE, END]
        );
        assert!(!up.padding);
    }

    #[test]
    fn nothing_to_send_yet_is_a_block_of_padding() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut sent = Vec::new();
        assert_eq!(
            up.write(&mut traffic, None, &mut fixed(499), &mut sent),
            Via::Outer
        );
        assert_eq!(blocks(&sent, true), vec![(CONTINUE, Vec::new(), 499 + 900)]);
        assert_eq!(
            traffic.to_look_at, PACKETS_TO_LOOK_AT,
            "nothing was looked at"
        );
        // The receiver gets no content from it and keeps expecting blocks.
        let mut down = Unpadder::new();
        let mut content = Vec::new();
        assert!(!down.read(&mut Traffic::new(ID), &sent, &mut content));
        assert!(content.is_empty());
        assert!(down.within_padding);
    }

    #[test]
    fn blocks_are_read_however_the_bytes_are_cut() {
        // Three blocks: two that continue and one that ends, followed by
        // data that is not padded.
        let mut stream = Vec::new();
        let mut padder = Padder::new(ID);
        let mut random = fixed(11);
        padder.block(b"first", CONTINUE, true, &mut random, &mut stream);
        padder.block(&[0x42; 3000], CONTINUE, false, &mut random, &mut stream);
        padder.block(b"last", END, false, &mut random, &mut stream);
        stream.extend_from_slice(b"plain tail");
        let mut expected = b"first".to_vec();
        expected.extend_from_slice(&[0x42; 3000]);
        expected.extend_from_slice(b"last");
        expected.extend_from_slice(b"plain tail");

        for cut in [1usize, 2, 5, 16, 21, 22, 100, 4096, stream.len()] {
            let mut traffic = Traffic::new(ID);
            let mut down = Unpadder::new();
            let mut content = Vec::new();
            // Even the very first piece - the one that has to be
            // recognised as starting with the id - may arrive in pieces
            // shorter than the id and header together (16 + 5 bytes).
            for piece in stream.chunks(cut) {
                assert!(!down.read(&mut traffic, piece, &mut content));
            }
            assert_eq!(content, expected, "cut every {cut} bytes");
            assert!(!down.within_padding || traffic.to_look_at > 0);
        }
    }

    #[test]
    fn a_first_block_split_below_the_id_and_header_is_still_recognised() {
        // The exact split the id/header detection used to get wrong: the
        // very first read ends partway through the user id itself.
        let mut stream = Vec::new();
        let mut padder = Padder::new(ID);
        padder.block(b"hello", END, false, &mut fixed(0), &mut stream);
        stream.extend_from_slice(b"plain tail");
        let mut expected = b"hello".to_vec();
        expected.extend_from_slice(b"plain tail");

        for split in 0..BLOCK_OVERHEAD {
            let mut traffic = Traffic::new(ID);
            let mut down = Unpadder::new();
            let mut content = Vec::new();
            assert!(!down.read(&mut traffic, &stream[..split], &mut content));
            // Nothing should have been emitted yet: not enough has
            // arrived to tell this is padded data at all.
            assert!(content.is_empty(), "split at {split}");
            assert!(!down.read(&mut traffic, &stream[split..], &mut content));
            assert_eq!(content, expected, "split at {split}");
        }
    }

    #[test]
    fn a_header_cut_in_the_middle_is_not_taken_for_the_end_of_the_padding() {
        let mut stream = Vec::new();
        let mut padder = Padder::new(ID);
        padder.block(b"one", CONTINUE, false, &mut fixed(0), &mut stream);
        padder.block(b"two", END, false, &mut fixed(0), &mut stream);
        // Cut after the command byte of the second block.
        let cut = 16 + 5 + 3 + 1;
        let mut traffic = Traffic::new(ID);
        traffic.to_look_at = 0;
        let mut down = Unpadder::new();
        let mut content = Vec::new();
        down.read(&mut traffic, &stream[..cut], &mut content);
        assert!(down.within_padding);
        down.read(&mut traffic, &stream[cut..], &mut content);
        assert_eq!(content, b"onetwo");
        assert!(!down.within_padding);
    }

    #[test]
    fn data_that_does_not_begin_with_the_id_is_passed_on_as_it_is() {
        let mut traffic = Traffic::new(ID);
        let mut down = Unpadder::new();
        let mut content = Vec::new();
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        assert!(!down.read(&mut traffic, plain, &mut content));
        assert_eq!(content, plain);
    }

    #[test]
    fn after_direct_everything_is_content() {
        let mut stream = Vec::new();
        let mut padder = Padder::new(ID);
        padder.block(b"records", DIRECT, false, &mut fixed(9), &mut stream);
        // Bytes that came in the same piece after the block.
        stream.extend_from_slice(b"+rest");
        let mut traffic = Traffic::new(ID);
        let mut down = Unpadder::new();
        let mut content = Vec::new();
        assert!(down.read(&mut traffic, &stream, &mut content));
        assert_eq!(content, b"records+rest");
        assert!(down.read(&mut traffic, b"raw", &mut content));
        assert_eq!(content, b"records+restraw");
    }

    #[test]
    fn a_large_write_is_split_into_blocks_that_fit() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut random = fixed(255);
        // 20 000 bytes that are not TLS.
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut sent = Vec::new();
        up.write(&mut traffic, Some(&data), &mut random, &mut sent);
        let mut rest = &sent[16..];
        let mut content = Vec::new();
        let mut first = true;
        while !rest.is_empty() {
            let length = usize::from(rest[1]) << 8 | usize::from(rest[2]);
            let padding = usize::from(rest[3]) << 8 | usize::from(rest[4]);
            let total = 5 + length + padding + if first { 16 } else { 0 };
            assert!(total <= BLOCK_SIZE, "a block of {total} bytes");
            assert_eq!(rest[0], CONTINUE);
            content.extend_from_slice(&rest[5..5 + length]);
            rest = &rest[5 + length + padding..];
            first = false;
        }
        assert_eq!(content, data);

        // The receiver puts it together again.
        let mut down = Unpadder::new();
        let mut received = Vec::new();
        let mut receiver = Traffic::new(ID);
        for piece in sent.chunks(1500) {
            down.read(&mut receiver, piece, &mut received);
        }
        assert_eq!(received, data);
    }

    #[test]
    fn several_records_in_one_write_end_with_the_command() {
        let mut traffic = Traffic::new(ID);
        traffic.look_at(&client_hello());
        traffic.look_at(&server_hello(0x1302, true));
        let mut up = Padder::new(ID);
        // Two full packets of records and a shorter one.
        let mut data = Vec::new();
        for _ in 0..5 {
            data.extend_from_slice(&application_data(4000));
        }
        let mut sent = Vec::new();
        assert_eq!(
            up.write(&mut traffic, Some(&data), &mut fixed(1), &mut sent),
            Via::Outer
        );
        let mut down = Unpadder::new();
        let mut received = Vec::new();
        let mut receiver = Traffic::new(ID);
        assert!(down.read(&mut receiver, &sent, &mut received));
        assert_eq!(received, data);
        // And the next write of the sender is direct.
        sent.clear();
        assert_eq!(
            up.write(&mut traffic, Some(&data), &mut fixed(1), &mut sent),
            Via::Socket
        );
        assert_eq!(sent, data);
    }

    #[test]
    fn whole_records_are_told_from_everything_else() {
        assert!(is_complete_records(&application_data(1)));
        let mut two = application_data(10);
        two.extend_from_slice(&application_data(20));
        assert!(is_complete_records(&two));
        assert!(!is_complete_records(&two[..two.len() - 1]));
        assert!(!is_complete_records(&[0x17, 0x03, 0x03, 0x00, 0x00]));
        assert!(!is_complete_records(&[0x16, 0x03, 0x03, 0x00, 0x01, 0x00]));
        assert!(!is_complete_records(&[0x17, 0x03]));
        assert!(is_complete_records(&[]));
    }

    #[test]
    fn steady_state_write_passes_through_without_padding() {
        let mut traffic = Traffic::new(ID);
        let mut up = Padder::new(ID);
        let mut out = Vec::new();
        // Force padding off with non-TLS traffic.
        for _ in 0..8 {
            up.write(&mut traffic, Some(b"plain"), &mut fixed(0), &mut out);
        }
        assert!(!up.padding);
        out.clear();
        let payload = vec![0x42u8; BLOCK_SIZE + 123];
        assert_eq!(
            up.write(&mut traffic, Some(&payload), &mut fixed(0), &mut out),
            Via::Outer
        );
        assert_eq!(out, payload);
        // Zeroizing drop path leaves no panic on populated or empty Padder.
        drop(Padder::new(ID));
        drop(up);
        drop(traffic);
    }
}
