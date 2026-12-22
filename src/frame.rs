//! WebSocket framing (RFC 6455), without a buffer per connection.

use std::time::Instant;

pub const MAX_MESSAGE: usize = 64 * 1024;

pub const TEXT: u8 = 1;
pub const CLOSE: u8 = 8;
pub const PONG: u8 = 10;

#[derive(Debug, PartialEq)]
pub enum Event<'a> {
    Message(&'a [u8]),
    Ping(&'a [u8]),
    Close,
    /// A message is over the limit. No messages are reported after this.
    TooBig,
}

#[derive(Debug, PartialEq)]
pub struct ProtocolError;

/// Owns memory only while a frame or message is incomplete.
#[derive(Default)]
pub struct Decoder {
    incomplete_frame: Vec<u8>,
    fragments: Option<Vec<u8>>,
    /// What is still to come of a frame that is too big.
    to_skip: u64,
    was_too_big: bool,
    waiting_since: Option<Instant>,
}

struct Header {
    is_final: bool,
    opcode: u8,
    mask: [u8; 4],
    size: usize,
    body_len: u64,
}

fn read_header(bytes: &[u8]) -> Result<Option<Header>, ProtocolError> {
    let &[first, second, ..] = bytes else {
        return Ok(None);
    };
    let is_final = first & 0x80 != 0;
    let opcode = first & 0x0f;
    let is_control = opcode >= 8;
    let short_len = second & 0x7f;

    let has_reserved_bits = first & 0x70 != 0;
    let is_masked = second & 0x80 != 0;
    let is_known = matches!(opcode, 0..=2 | 8..=10);
    let is_bad_control = is_control && (!is_final || short_len > 125);
    if has_reserved_bits || !is_masked || !is_known || is_bad_control {
        return Err(ProtocolError);
    }

    let len_size = match short_len {
        126 => 2,
        127 => 8,
        _ => 0,
    };
    let size = 2 + len_size + 4;
    if bytes.len() < size {
        return Ok(None);
    }

    let body_len = match len_size {
        0 => u64::from(short_len),
        _ => bytes[2..2 + len_size]
            .iter()
            .fold(0, |len, &byte| len << 8 | u64::from(byte)),
    };
    Ok(Some(Header {
        is_final,
        opcode,
        mask: [
            bytes[size - 4],
            bytes[size - 3],
            bytes[size - 2],
            bytes[size - 1],
        ],
        size,
        body_len,
    }))
}

impl Decoder {
    /// Bytes of memory owned.
    pub fn held(&self) -> usize {
        self.incomplete_frame.capacity() + self.fragments.as_ref().map_or(0, Vec::capacity)
    }

    /// When the message that is still incomplete began to arrive.
    pub fn waiting_since(&self) -> Option<Instant> {
        self.waiting_since
    }

    /// Reports each complete message. `chunk` is scratch space: it is unmasked
    /// in place, and whatever must be kept is copied out.
    pub fn feed(
        &mut self,
        chunk: &mut [u8],
        mut on_event: impl FnMut(Event),
    ) -> Result<(), ProtocolError> {
        self.feed_bytes(chunk, &mut on_event)?;

        if self.incomplete_frame.is_empty() && self.fragments.is_none() {
            self.waiting_since = None;
        } else {
            self.waiting_since.get_or_insert_with(Instant::now);
        }
        Ok(())
    }

    fn feed_bytes(
        &mut self,
        chunk: &mut [u8],
        on_event: &mut impl FnMut(Event),
    ) -> Result<(), ProtocolError> {
        if self.incomplete_frame.is_empty() {
            let used = self.decode(chunk, on_event)?;
            self.incomplete_frame = chunk[used..].to_vec();
            return Ok(());
        }

        let mut bytes = std::mem::take(&mut self.incomplete_frame);
        bytes.extend_from_slice(chunk);
        let used = self.decode(&mut bytes, on_event)?;

        if used == 0 {
            self.incomplete_frame = bytes;
        } else if used < bytes.len() {
            // A fresh buffer, so that a finished frame's capacity isn't kept.
            self.incomplete_frame = bytes[used..].to_vec();
        }
        Ok(())
    }

    fn decode(
        &mut self,
        bytes: &mut [u8],
        on_event: &mut impl FnMut(Event),
    ) -> Result<usize, ProtocolError> {
        let mut used = 0;

        loop {
            let skipped = self.to_skip.min((bytes.len() - used) as u64);
            self.to_skip -= skipped;
            used += skipped as usize;

            let Some(header) = read_header(&bytes[used..])? else {
                break;
            };
            let start = used + header.size;

            if header.body_len > MAX_MESSAGE as u64 {
                self.to_skip = header.body_len;
                used = start;
                self.refuse(on_event);
                continue;
            }

            let end = start + header.body_len as usize;
            let Some(body) = bytes.get_mut(start..end) else {
                break;
            };

            for (byte, mask) in body.iter_mut().zip(header.mask.iter().cycle()) {
                *byte ^= mask;
            }
            self.handle(&header, body, on_event)?;
            if self.fragments.is_none() {
                // Whatever follows is a new message, with its own time.
                self.waiting_since = None;
            }
            used = end;
        }

        Ok(used)
    }

    fn refuse(&mut self, on_event: &mut impl FnMut(Event)) {
        self.fragments = None;
        if !self.was_too_big {
            self.was_too_big = true;
            on_event(Event::TooBig);
        }
    }

    fn handle(
        &mut self,
        header: &Header,
        body: &[u8],
        on_event: &mut impl FnMut(Event),
    ) -> Result<(), ProtocolError> {
        match (header.opcode, &mut self.fragments) {
            (CLOSE, _) => on_event(Event::Close),
            (9, _) => on_event(Event::Ping(body)),
            (PONG, _) => {}
            _ if self.was_too_big => {}
            (0, Some(fragments)) => {
                if fragments.len() + body.len() > MAX_MESSAGE {
                    self.refuse(on_event);
                    return Ok(());
                }
                fragments.extend_from_slice(body);

                if header.is_final {
                    let message = self.fragments.take().unwrap_or_default();
                    on_event(Event::Message(&message));
                }
            }
            (1 | 2, None) if header.is_final => on_event(Event::Message(body)),
            (1 | 2, None) => self.fragments = Some(body.to_vec()),
            _ => return Err(ProtocolError),
        }
        Ok(())
    }
}

pub fn encode(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(body.len() + 10);
    frame.push(0x80 | opcode);

    match body.len() {
        len @ 0..=125 => frame.push(len as u8),
        len @ 126..=0xffff => {
            frame.push(126);
            frame.extend((len as u16).to_be_bytes());
        }
        len => {
            frame.push(127);
            frame.extend((len as u64).to_be_bytes());
        }
    }

    frame.extend_from_slice(body);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASK: [u8; 4] = [7, 91, 33, 200];

    fn masked(first: u8, body: &[u8]) -> Vec<u8> {
        let mut frame = encode(0, body);
        let header = frame.len() - body.len();
        frame[0] = first;
        frame[1] |= 0x80;
        frame.truncate(header);
        frame.extend(MASK);
        frame.extend(body.iter().zip(MASK.iter().cycle()).map(|(b, m)| b ^ m));
        frame
    }

    fn feed_in_chunks(bytes: &[u8], size: usize) -> Result<(Vec<Vec<u8>>, Decoder), ProtocolError> {
        let mut decoder = Decoder::default();
        let mut seen = vec![];
        for chunk in bytes.chunks(size) {
            decoder.feed(&mut chunk.to_vec(), |event| {
                seen.push(match event {
                    Event::Message(body) => body.to_vec(),
                    Event::Ping(body) => [b"ping:", body].concat(),
                    Event::Close => b"close".to_vec(),
                    Event::TooBig => b"too big".to_vec(),
                })
            })?;
        }
        Ok((seen, decoder))
    }

    fn is_refused(bytes: &[u8]) -> bool {
        feed_in_chunks(bytes, bytes.len()).is_err()
    }

    #[test]
    fn decodes_the_same_however_the_bytes_are_split() {
        let long = vec![b'x'; 300];
        let bytes = [
            masked(0x81, b"hello"),
            masked(0x01, b"frag"),
            masked(0x89, b"hi"),
            masked(0x00, b"men"),
            masked(0x80, b"ted"),
            masked(0x81, b""),
            masked(0x81, &long),
            masked(0x88, &[3, 232]),
        ]
        .concat();
        let expected = [
            &b"hello"[..],
            b"ping:hi",
            b"fragmented",
            b"",
            &long,
            b"close",
        ];

        for size in 1..=bytes.len() {
            let (seen, decoder) = feed_in_chunks(&bytes, size).unwrap();
            assert_eq!(seen, expected, "in chunks of {size}");
            assert_eq!(decoder.incomplete_frame.capacity(), 0);
            assert!(decoder.fragments.is_none());
        }
    }

    #[test]
    fn accepts_the_largest_message_but_no_larger() {
        let largest = masked(0x81, &vec![b'x'; MAX_MESSAGE]);
        assert_eq!(
            feed_in_chunks(&largest, 1000).unwrap().0[0].len(),
            MAX_MESSAGE
        );

        let too_big = masked(0x81, &vec![b'x'; MAX_MESSAGE + 1]);
        let too_big_together = [masked(0x01, &largest[..MAX_MESSAGE]), masked(0x80, b"x")].concat();
        let too_big_first = [masked(0x01, &largest), masked(0x80, b"x")].concat();
        for message in [too_big, too_big_together, too_big_first] {
            let bytes = [message, masked(0x88, &[3, 241])].concat();
            for size in [1000, bytes.len()] {
                let (seen, decoder) = feed_in_chunks(&bytes, size).unwrap();
                assert_eq!(seen, [&b"too big"[..], b"close"]);
                assert_eq!(decoder.held(), 0);
            }
        }

        let endless = [
            0x81, 0xff, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0,
        ];
        assert_eq!(feed_in_chunks(&endless, 14).unwrap().0, [b"too big"]);
    }

    #[test]
    fn holds_only_what_is_still_incomplete() {
        let big = masked(0x81, &vec![b'x'; MAX_MESSAGE]);
        let tiny = masked(0x81, b"hi");
        let split = big.len() - 100;

        // Finishing the big frame and starting a tiny one in the same read
        // must not keep the big frame's buffer.
        let mut decoder = Decoder::default();
        decoder.feed(&mut big[..split].to_vec(), |_| {}).unwrap();
        assert!(decoder.held() >= split);
        let mut rest = [&big[split..], &tiny[..2]].concat();
        decoder.feed(&mut rest, |_| {}).unwrap();
        assert_eq!(decoder.held(), 2);
    }

    #[test]
    fn refuses_invalid_frames() {
        assert!(is_refused(&encode(TEXT, b"unmasked")));
        assert!(is_refused(&masked(0xc1, b"reserved bit")));
        assert!(is_refused(&masked(0x83, b"unknown opcode")));
        assert!(is_refused(&masked(0x80, b"nothing to continue")));
        assert!(is_refused(&masked(0x09, b"fragmented ping")));
        assert!(is_refused(&masked(0x89, &[0; 126])));
        assert!(is_refused(
            &[masked(0x01, b"a"), masked(0x81, b"b")].concat()
        ));
    }

    #[test]
    fn survives_random_bytes() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for _ in 0..50_000 {
            let len = 1 + random() as usize % 64;
            let mut bytes: Vec<u8> = (0..len).map(|_| random() as u8).collect();
            // Makes most frames plausible, so that decoding gets further.
            bytes[0] &= 0x8f;
            if let Some(second) = bytes.get_mut(1) {
                *second = 0x80 | (*second & 0x1f);
            }
            let _ = feed_in_chunks(&bytes, 1 + random() as usize % len);
        }
    }
}
