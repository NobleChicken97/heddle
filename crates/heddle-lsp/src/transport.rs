//! Content-Length framed JSON-RPC transport (the LSP base protocol).
//!
//! The wire format is a header block (`Content-Length: <bytes>\r\n\r\n`) followed by
//! exactly that many bytes of UTF-8 JSON. Headers are case-insensitive; other headers
//! such as `Content-Type` are ignored.

use std::io::{self, BufRead, Write};

/// Largest accepted message body. A larger `Content-Length` is rejected
/// before allocation, so a hostile or broken peer cannot force a huge
/// allocation by declaring one.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// Reads `Content-Length` framed messages from a buffered stream.
#[derive(Debug)]
pub struct FrameReader<R> {
    reader: R,
}

impl<R: BufRead> FrameReader<R> {
    /// Wraps `reader`.
    pub fn new(reader: R) -> Self {
        Self { reader }
    }

    /// Reads the next message body.
    ///
    /// Returns `Ok(None)` on a clean end of stream before any header byte, so a client
    /// that closes stdin without `exit` ends the loop instead of erroring.
    ///
    /// # Errors
    ///
    /// Returns `InvalidData` for a malformed header, a missing or unparsable
    /// `Content-Length`, a `Content-Length` over the size cap, a truncated
    /// body, or a body that is not UTF-8.
    pub fn read_message(&mut self) -> io::Result<Option<String>> {
        let mut length: Option<usize> = None;
        let mut saw_header = false;
        let mut line = String::new();

        loop {
            line.clear();
            let read = self.reader.read_line(&mut line)?;
            if read == 0 {
                if !saw_header {
                    return Ok(None);
                }
                return Err(invalid("unexpected end of stream in headers"));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                if saw_header {
                    break;
                }
                continue;
            }
            saw_header = true;
            if let Some((name, value)) = trimmed.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-length") {
                    let parsed = value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| invalid("invalid Content-Length header"))?;
                    length = Some(parsed);
                }
            }
        }

        let length = length.ok_or_else(|| invalid("missing Content-Length header"))?;
        if length > MAX_MESSAGE_BYTES {
            return Err(invalid("message too large"));
        }
        let mut body = vec![0_u8; length];
        self.reader.read_exact(&mut body)?;
        String::from_utf8(body)
            .map(Some)
            .map_err(|_| invalid("message body is not UTF-8"))
    }
}

/// Writes one JSON value as a `Content-Length` framed message and flushes.
///
/// # Errors
///
/// Returns the underlying I/O error from the write or flush.
pub fn write_message<W: Write>(writer: &mut W, message: &serde_json::Value) -> io::Result<()> {
    let body = serde_json::to_string(message)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    writer.flush()
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::{FrameReader, write_message};
    use serde_json::json;
    use std::io::{self, BufReader, Cursor, Read};

    #[test]
    fn reads_multiple_messages_from_one_buffer() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &json!({"jsonrpc": "2.0", "id": 1})).expect("write");
        write_message(&mut bytes, &json!({"jsonrpc": "2.0", "id": 2})).expect("write");

        let mut reader = FrameReader::new(BufReader::new(Cursor::new(bytes)));
        let first: serde_json::Value =
            serde_json::from_str(&reader.read_message().expect("read").expect("message"))
                .expect("json");
        let second: serde_json::Value =
            serde_json::from_str(&reader.read_message().expect("read").expect("message"))
                .expect("json");
        assert_eq!(first["id"], 1);
        assert_eq!(second["id"], 2);
        assert!(reader.read_message().expect("eof").is_none());
    }

    /// A reader that hands out one byte per `read` call, so a frame arrives in pieces.
    struct Trickle {
        bytes: Vec<u8>,
        position: usize,
    }

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.position >= self.bytes.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.bytes[self.position];
            self.position += 1;
            Ok(1)
        }
    }

    #[test]
    fn reassembles_a_message_split_across_reads() {
        let body = r#"{"jsonrpc":"2.0","method":"initialized"}"#;
        let framed = format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut reader = FrameReader::new(BufReader::new(Trickle {
            bytes: framed.into_bytes(),
            position: 0,
        }));
        assert_eq!(reader.read_message().expect("read").expect("message"), body);
    }

    #[test]
    fn rejects_a_missing_content_length() {
        let mut reader = FrameReader::new(BufReader::new(Cursor::new(
            b"Content-Type: application/json\r\n\r\n{}".to_vec(),
        )));
        let error = reader.read_message().expect_err("error");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_a_content_length_over_the_cap_without_allocating() {
        let framed = format!("Content-Length: {}\r\n\r\n", super::MAX_MESSAGE_BYTES + 1);
        let mut reader = FrameReader::new(BufReader::new(Cursor::new(framed.into_bytes())));
        let error = reader.read_message().expect_err("error");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("message too large"), "{error}");
    }

    #[test]
    fn header_name_is_case_insensitive() {
        let body = "{}";
        let framed = format!("content-length: {}\r\n\r\n{body}", body.len());
        let mut reader = FrameReader::new(BufReader::new(Cursor::new(framed.into_bytes())));
        assert_eq!(reader.read_message().expect("read"), Some(body.to_owned()));
    }
}
