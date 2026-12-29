//! The outer TLS (or REALITY) layer of a connection as a plain byte stream.
//!
//! The VLESS connection drives its TLS layer by hand, one record at a time,
//! because it has to switch the Vision flow to raw records. The transports
//! that run another protocol inside the outer layer (gRPC and XHTTP, which
//! speak HTTP/2) need an ordinary `AsyncRead` + `AsyncWrite` instead. This is
//! that: the socket and the layer, with the bytes read during the handshake
//! that the layer has not taken yet.
//!
//! Plaintext is accepted only once the TLS records of the previous write
//! have reached the socket, so a slow peer holds the sender back instead of
//! letting the buffers grow.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use rustls::Connection;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};

/// Bytes read from the socket at a time.
const CHUNK: usize = 16 * 1024;

pub struct OuterIo {
    socket: TcpStream,
    layer: Connection,
    /// Raw TLS bytes from the socket that the layer has not taken yet.
    inbound: Vec<u8>,
    /// How much of `inbound` has been handed to `layer`.
    inbound_offset: usize,
    /// Reusable buffer for socket reads so `poll_read` does not allocate on
    /// every poll (including `Poll::Pending`).
    read_buf: Box<[u8]>,
    /// Raw TLS bytes the layer has produced that the socket has not taken.
    outbound: Vec<u8>,
    /// How much of `outbound` has been written to the socket.
    sent: usize,
    /// Whether `send_close_notify` has already been queued.
    close_sent: bool,
}

impl OuterIo {
    /// The layer must have finished its handshake; `inbound` is what was
    /// read from the socket beyond it.
    pub fn new(socket: TcpStream, layer: Connection, inbound: Vec<u8>) -> OuterIo {
        OuterIo {
            socket,
            layer,
            inbound,
            inbound_offset: 0,
            read_buf: vec![0u8; CHUNK].into_boxed_slice(),
            outbound: Vec::new(),
            sent: 0,
            close_sent: false,
        }
    }

    fn compact_inbound(&mut self) {
        if self.inbound_offset == self.inbound.len() {
            self.inbound.clear();
            self.inbound_offset = 0;
        } else if self.inbound_offset >= 4096 && self.inbound_offset * 2 >= self.inbound.len() {
            self.inbound.drain(..self.inbound_offset);
            self.inbound_offset = 0;
        }
    }

    /// Gives the layer the raw bytes it has not taken, as far as it takes
    /// them, and processes the records it now has. The records are processed
    /// after each part the layer takes: its buffer holds only so much.
    fn feed(&mut self) -> io::Result<bool> {
        let mut progressed = false;
        while self.inbound_offset < self.inbound.len() {
            let mut slice: &[u8] = &self.inbound[self.inbound_offset..];
            let before = slice.len();
            let read = match self.layer.read_tls(&mut slice) {
                Ok(read) => read,
                // rustls asks to be drained first: its buffer of decrypted
                // bytes is full. The reader takes them; this continues then.
                Err(err) if err.kind() == io::ErrorKind::Other => break,
                Err(err) => return Err(err),
            };
            let consumed = before - slice.len();
            self.inbound_offset += consumed;
            if read == 0 {
                break;
            }
            self.layer
                .process_new_packets()
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            self.take_records()?;
            progressed = true;
        }
        self.compact_inbound();
        Ok(progressed)
    }

    /// Takes out of the layer the records it wants to send.
    fn take_records(&mut self) -> io::Result<()> {
        while self.layer.wants_write() {
            self.layer.write_tls(&mut self.outbound)?;
        }
        Ok(())
    }

    /// Writes what is waiting in `outbound` to the socket.
    fn poll_flush_outbound(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.sent < self.outbound.len() {
            match Pin::new(&mut self.socket).poll_write(cx, &self.outbound[self.sent..]) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
                }
                Poll::Ready(Ok(written)) => self.sent += written,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.outbound.clear();
        self.sent = 0;
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for OuterIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            // What the layer has already decrypted comes first.
            match io::Read::read(&mut this.layer.reader(), buf.initialize_unfilled()) {
                // A clean end of the TLS session.
                Ok(0) => return Poll::Ready(Ok(())),
                Ok(read) => {
                    buf.advance(read);
                    return Poll::Ready(Ok(()));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) => return Poll::Ready(Err(err)),
            }
            // Then whatever came from the socket and is not taken yet.
            if this.inbound_offset < this.inbound.len() {
                match this.feed() {
                    Ok(true) => {
                        // Flush any post-handshake TLS records (e.g. KeyUpdate
                        // response) immediately even on read-only streams.
                        if !this.outbound.is_empty() {
                            if let Poll::Ready(Err(err)) = this.poll_flush_outbound(cx) {
                                return Poll::Ready(Err(err));
                            }
                        }
                        continue;
                    }
                    // Nothing taken: the rest of a record has to come first.
                    Ok(false) => {}
                    Err(err) => {
                        tracing::debug!(%err, "the TLS layer of the outer connection refused what the server sent");
                        return Poll::Ready(Err(err));
                    }
                }
                // Records the layer answers with go out before anything else.
                if let Poll::Ready(Err(err)) = this.poll_flush_outbound(cx) {
                    return Poll::Ready(Err(err));
                }
            }
            // Then more from the socket.
            let mut chunk_buf = ReadBuf::new(&mut this.read_buf);
            match Pin::new(&mut this.socket).poll_read(cx, &mut chunk_buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Ready(Ok(())) => {
                    let got = chunk_buf.filled();
                    if got.is_empty() {
                        // The server closed the socket without closing the
                        // TLS session: a truncated stream, as rustls reports.
                        return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                    }
                    this.inbound.extend_from_slice(got);
                }
            }
        }
    }
}

impl AsyncWrite for OuterIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        // The records of the previous write go first: until they are on the
        // socket, nothing new is accepted.
        if let Poll::Ready(Err(err)) = this.poll_flush_outbound(cx) {
            return Poll::Ready(Err(err));
        }
        if this.sent < this.outbound.len() {
            return Poll::Pending;
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let written = io::Write::write(&mut this.layer.writer(), buf)?;
        this.take_records()?;
        // Sent now if the socket takes them; otherwise they wait for the next
        // write or flush, and the bytes count as accepted.
        if let Poll::Ready(Err(err)) = this.poll_flush_outbound(cx) {
            return Poll::Ready(Err(err));
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match this.poll_flush_outbound(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut this.socket).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.close_sent {
            this.close_sent = true;
            this.layer.send_close_notify();
            this.take_records()?;
        }
        if let Poll::Ready(Err(err)) = this.poll_flush_outbound(cx) {
            return Poll::Ready(Err(err));
        }
        if this.sent < this.outbound.len() {
            return Poll::Pending;
        }
        Pin::new(&mut this.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::{
        pki_types::{PrivateKeyDer, ServerName},
        ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    fn tls_pair() -> (Connection, Connection) {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = cert.cert.der().clone();
        let key_der = PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();

        let server_cfg = Arc::new(
            ServerConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let mut client =
            ClientConnection::new(client_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let mut server = ServerConnection::new(server_cfg).unwrap();
        let mut buf = Vec::new();
        while client.is_handshaking() || server.is_handshaking() {
            while client.wants_write() {
                client.write_tls(&mut buf).unwrap();
            }
            if !buf.is_empty() {
                let mut rest = &buf[..];
                while !rest.is_empty() {
                    server.read_tls(&mut rest).unwrap();
                    server.process_new_packets().unwrap();
                }
                buf.clear();
            }
            while server.wants_write() {
                server.write_tls(&mut buf).unwrap();
            }
            if !buf.is_empty() {
                let mut rest = &buf[..];
                while !rest.is_empty() {
                    client.read_tls(&mut rest).unwrap();
                    client.process_new_packets().unwrap();
                }
                buf.clear();
            }
        }
        (Connection::Client(client), Connection::Server(server))
    }

    #[tokio::test]
    async fn round_trip_shutdown_compact_and_truncated_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client_conn, server_conn) = tls_pair();
        let (client_sock, server_sock) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let mut client = OuterIo::new(client_sock.unwrap(), client_conn, Vec::new());
        let mut server = OuterIo::new(server_sock.unwrap().0, server_conn, Vec::new());

        client.write_all(b"ping").await.unwrap();
        client.flush().await.unwrap();
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        client.shutdown().await.unwrap();
        let mut eof = [0u8; 1];
        assert_eq!(server.read(&mut eof).await.unwrap(), 0);

        // compact_inbound drops drained prefix when offset >= 4096 and >= half.
        server.inbound = vec![1u8; 8192];
        server.inbound_offset = 4096;
        server.compact_inbound();
        assert_eq!(server.inbound.len(), 4096);
        assert_eq!(server.inbound_offset, 0);
        server.inbound_offset = 4096;
        server.compact_inbound();
        assert!(server.inbound.is_empty());

        // Raw TCP close without TLS close_notify reports UnexpectedEof.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client_conn, _server_conn) = tls_pair();
        let (client_sock, server_sock) = tokio::join!(TcpStream::connect(addr), listener.accept());
        drop(server_sock.unwrap().0);
        let mut client = OuterIo::new(client_sock.unwrap(), client_conn, Vec::new());
        let err = client.read(&mut eof).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn large_multi_record_transfer_empty_write_idempotent_shutdown_and_corrupt_tls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client_conn, server_conn) = tls_pair();
        let (client_sock, server_sock) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let mut client = OuterIo::new(client_sock.unwrap(), client_conn, Vec::new());
        let mut server = OuterIo::new(server_sock.unwrap().0, server_conn, Vec::new());

        // Empty write is a no-op returning 0.
        assert_eq!(client.write(&[]).await.unwrap(), 0);

        // Multi-record payload (> 3x CHUNK) transfers intact in both directions.
        let payload: Vec<u8> = (0..(CHUNK * 3 + 123)).map(|i| (i % 251) as u8).collect();
        let send_payload = payload.clone();
        let writer = tokio::spawn(async move {
            client.write_all(&send_payload).await.unwrap();
            client.flush().await.unwrap();
            client.shutdown().await.unwrap();
            // Second shutdown must be idempotent without re-queueing close_notify.
            client.shutdown().await.unwrap();
        });
        let mut received = vec![0u8; payload.len()];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(received, payload);
        let mut eof = [0u8; 1];
        assert_eq!(server.read(&mut eof).await.unwrap(), 0);
        writer.await.unwrap();

        // compact_inbound keeps prefix when below threshold.
        server.inbound = vec![2u8; 8192];
        server.inbound_offset = 2048;
        server.compact_inbound();
        assert_eq!(server.inbound.len(), 8192);
        assert_eq!(server.inbound_offset, 2048);

        // Garbage TLS record is rejected as InvalidData.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client_conn, _server_conn) = tls_pair();
        let (client_sock, server_sock) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let mut peer = server_sock.unwrap().0;
        peer.write_all(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
            .await
            .unwrap();
        let mut client = OuterIo::new(client_sock.unwrap(), client_conn, Vec::new());
        let err = client.read(&mut eof).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
