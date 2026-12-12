//! One loopback WebSocket exchange for the compatibility page.
use std::io::{self, Read, Write};

pub(super) fn echo(
    mut reader: impl Read,
    mut writer: impl Write,
    headers: &[String],
    port: u16,
) -> io::Result<()> {
    let header = |name: &str| {
        headers.iter().find_map(|line| {
            let (field, value) = line.split_once(':')?;
            field.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    };
    let origin = format!("http://127.0.0.1:{port}");
    if header("origin") != Some(origin.as_str())
        || !header("upgrade").is_some_and(|s| s.eq_ignore_ascii_case("websocket"))
        || header("sec-websocket-version") != Some("13")
    {
        return Err(io::Error::other("unexpected WebSocket handshake"));
    }
    let key = header("sec-websocket-key").ok_or_else(|| io::Error::other("missing socket key"))?;
    let accept = crate::proxy::vless::ws::accept_key(key);
    write!(
        writer,
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )?;
    writer.flush()?;

    // The page sends exactly one UUID. Only accept a final masked text
    // frame of this size. No allocations based on the peer's length.
    let mut header = [0; 6];
    reader.read_exact(&mut header)?;
    if header[..2] != [0x81, 0x80 | 36] {
        return Err(io::Error::other("expected masked UUID frame"));
    }
    let mut token = [0; 36];
    reader.read_exact(&mut token)?;
    for (index, byte) in token.iter_mut().enumerate() {
        *byte ^= header[2 + index % 4];
    }
    writer.write_all(&[0x81, 36])?;
    writer.write_all(&token)?;
    writer.write_all(&[0x88, 2, 0x03, 0xe8])?; // Normal closure (1000).
    writer.flush()?;
    reader.read_exact(&mut header)?;
    if header[..2] != [0x88, 0x82] {
        return Err(io::Error::other("missing close acknowledgement"));
    }
    let mut code = [0; 2];
    reader.read_exact(&mut code)?;
    if [code[0] ^ header[2], code[1] ^ header[3]] != 1000_u16.to_be_bytes() {
        return Err(io::Error::other("abnormal WebSocket close"));
    }
    Ok(())
}
